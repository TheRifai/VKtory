//! When the renderer waited for pipelines, what each of them cost, and whether a save of the pipeline
//! cache was copying meanwhile.
//!
//! The driver holds the cache's lock while `vkGetPipelineCacheData` copies it (Mesa
//! `vk_common_GetPipelineCacheData`), and making a pipeline looks up and inserts under the same lock: a draw
//! that needs a new pipeline during a save may wait for the whole copy. These lines show whether it does: one
//! per save and one per wait from [`LOG_WAIT`], both in ms since the backend's start, so they can be laid
//! over each other.
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A wait before a present is logged from here: one frame at 30 fps.
pub(crate) const LOG_WAIT: Duration = Duration::from_micros(33_300);
/// Pipelines named in a wait's line, the slowest first.
const NAMED: usize = 6;
/// The newest makings kept between two presents (a warm-up makes thousands that no draw waits for).
const KEPT: usize = 512;

/// One pipeline's making: queued, taken by a worker, given to the driver, done.
#[derive(Clone, Copy, Debug)]
pub struct Made {
    pub id: u64,
    pub queued: Instant,
    pub taken: Instant,
    /// `None`: it never reached the driver (its SPIR-V could not be read).
    pub driver: Option<Instant>,
    pub done: Instant,
}

/// A save's copy out of the driver; `to` is `None` while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Copy {
    from: Instant,
    to: Option<Instant>,
}

struct Log {
    made: std::collections::VecDeque<Made>,
    /// The copies since the last present, and the one running.
    copies: Vec<Copy>,
    /// Lines for the next present.
    lines: Vec<String>,
}

static LOG: Mutex<Log> = Mutex::new(Log { made: std::collections::VecDeque::new(), copies: Vec::new(), lines: Vec::new() });
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static SAVES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static DRIVER: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

fn log() -> std::sync::MutexGuard<'static, Log> {
    LOG.lock().unwrap_or_else(|e| e.into_inner())
}

/// The clock of these lines starts (the backend is made).
pub fn start() {
    START.get_or_init(Instant::now);
}

/// `t` in ms since [`start`].
fn at(t: Instant) -> u128 {
    t.saturating_duration_since(*START.get_or_init(Instant::now)).as_millis()
}

/// This thread gives its pipeline to the driver now.
pub fn to_driver() {
    DRIVER.set(Some(Instant::now()));
}

/// Runs `make` on a worker, which took the job for `id` (queued at `queued`) just now.
pub fn making<R>(id: u64, queued: Instant, make: impl FnOnce() -> R) -> R {
    let taken = Instant::now();
    DRIVER.set(None);
    let r = make();
    let m = Made { id, queued, taken, driver: DRIVER.take(), done: Instant::now() };
    let mut l = log();
    if l.made.len() == KEPT {
        l.made.pop_front();
    }
    l.made.push_back(m);
    r
}

/// A save of the cache, on the thread that does it: `copy` takes the bytes out of the driver, `write` puts
/// them into the file. Its line is logged at the next present.
pub fn save<D: AsRef<[u8]>>(why: &str, faults: impl Fn() -> i64, copy: impl FnOnce() -> Result<D, String>, write: impl FnOnce(&[u8]) -> Result<(), String>) -> Result<usize, String> {
    let (from, f0) = (Instant::now(), faults());
    log().copies.push(Copy { from, to: None });
    let data = copy();
    let to = Instant::now();
    if let Some(c) = log().copies.iter_mut().find(|c| c.from == from && c.to.is_none()) {
        c.to = Some(to);
    }
    let major = faults() - f0;
    let r = data.and_then(|d| write(d.as_ref()).map(|()| d.as_ref().len()));
    let n = SAVES.fetch_add(1, Relaxed) + 1;
    let size = match &r {
        Ok(b) => format!("{:.1} MB", *b as f64 / 1048576.0),
        Err(e) => format!("failed: {e}"),
    };
    let line = format!("vkback live: pipeline cache save {n} ({why}): copied out of the driver from {} to {} ms ({} ms, {major} major faults), file {} ms; {size}", at(from), at(to), (to - from).as_millis(), to.elapsed().as_millis());
    log().lines.push(line);
    r
}

/// The part of `from..to` in which a copy ran (one save at a time; overlapping ones count once).
fn copied(copies: &[Copy], from: Instant, to: Instant) -> Duration {
    let mut parts: Vec<(Instant, Instant)> = copies.iter().map(|c| (c.from.max(from), c.to.unwrap_or(to).min(to))).filter(|(a, b)| a < b).collect();
    parts.sort();
    let (mut sum, mut end) = (Duration::ZERO, from);
    for (a, b) in parts {
        let a = a.max(end);
        if a < b {
            sum += b - a;
            end = b;
        }
    }
    sum
}

/// One waited-for pipeline: its time in the queue, reading SPIR-V, in the driver, and when the driver was done.
fn named(m: &Made, copies: &[Copy], key: &str) -> String {
    let ms = |d: Duration| d.as_millis();
    match m.driver {
        Some(d) => format!(
            "[{:#x} {key} queued {} read {} driver {} ms, done at {}, {} ms of the driver's beside a save's copy]",
            m.id,
            ms(m.taken - m.queued),
            ms(d - m.taken),
            ms(m.done - d),
            at(m.done),
            ms(copied(copies, d, m.done))
        ),
        None => format!("[{:#x} {key} queued {} read {} ms, never given to the driver]", m.id, ms(m.taken - m.queued), ms(m.done - m.taken)),
    }
}

/// The end of a wait's line: the wait began at `began` and is over at `now`, `translating` of it went to
/// shaders being translated, for the pipelines `wanted` (`key` names one).
pub(crate) fn wait_tail(began: Instant, now: Instant, translating: Duration, wanted: &dyn Fn(u64) -> bool, key: &dyn Fn(u64) -> String) -> String {
    let l = log();
    let mut made: Vec<&Made> = l.made.iter().filter(|m| m.done >= began && wanted(m.id)).collect();
    made.sort_by_key(|m| std::cmp::Reverse(m.done - m.queued));
    let mut s = format!("; from {} to {} ms, translating {} ms, {} ms beside a save's copy", at(began), at(now), translating.as_millis(), copied(&l.copies, began, now).as_millis());
    for m in made.iter().take(NAMED) {
        s.push(' ');
        s.push_str(&named(m, &l.copies, &key(m.id)));
    }
    if made.len() > NAMED {
        s.push_str(&format!(" and {} more", made.len() - NAMED));
    }
    s
}

/// At a present, after its wait is logged: the saves' lines, and what this present no longer needs goes.
pub(crate) fn present() -> Vec<String> {
    let mut l = log();
    l.made.clear();
    l.copies.retain(|c| c.to.is_none());
    std::mem::take(&mut l.lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(t: Instant, n: u64) -> Instant {
        t + Duration::from_millis(n)
    }

    /// The part of a wait beside a copy: inside, across either end, a copy still running, two that overlap,
    /// one that only touches.
    #[test]
    fn the_part_of_a_wait_beside_a_copy() {
        let t = Instant::now();
        let c = |a, b: Option<u64>| Copy { from: ms(t, a), to: b.map(|b| ms(t, b)) };
        let part = |cs: &[Copy]| copied(cs, ms(t, 100), ms(t, 200)).as_millis();
        assert_eq!(part(&[]), 0);
        assert_eq!(part(&[c(120, Some(150))]), 30);
        assert_eq!(part(&[c(0, Some(130))]), 30);
        assert_eq!(part(&[c(180, Some(900))]), 20);
        assert_eq!(part(&[c(50, None)]), 100, "still running: to the wait's end");
        assert_eq!(part(&[c(150, Some(170)), c(110, Some(160))]), 60, "counted once");
        assert_eq!(part(&[c(0, Some(100)), c(200, Some(300))]), 0);
    }

    /// A pipeline's line splits its time and says how much of the driver's ran beside a copy.
    #[test]
    fn a_waited_for_pipeline_is_split_by_phase() {
        let t = Instant::now();
        let m = Made { id: 0x10, queued: t, taken: ms(t, 2), driver: Some(ms(t, 5)), done: ms(t, 905) };
        let s = named(&m, &[Copy { from: ms(t, 1), to: Some(ms(t, 900)) }], "ab12");
        assert!(s.starts_with("[0x10 ab12 queued 2 read 3 driver 900 ms, done at "), "{s}");
        assert!(s.ends_with(", 895 ms of the driver's beside a save's copy]"), "{s}");
        let s = named(&Made { driver: None, ..m }, &[], "ab12");
        assert_eq!(s, "[0x10 ab12 queued 2 read 903 ms, never given to the driver]");
    }

    /// The whole way, on real threads: a worker's making that lasts as long as a save's copy is named with
    /// it, a pipeline nobody waited for is not, and the save's line comes once. (The one test that uses the
    /// shared log.)
    #[test]
    fn a_wait_beside_a_save_says_so() {
        let began = Instant::now();
        let (go, gone) = std::sync::mpsc::channel();
        let saver = std::thread::spawn(move || {
            save(
                "test",
                || 7,
                || {
                    go.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(60));
                    Ok(vec![0u8; 1 << 20])
                },
                |b| if b.len() == 1 << 20 { Ok(()) } else { Err("short".into()) },
            )
        });
        gone.recv().unwrap();
        for id in [1, 2] {
            making(id, Instant::now(), || {
                to_driver();
                std::thread::sleep(Duration::from_millis(5));
            });
        }
        assert_eq!(saver.join().unwrap(), Ok(1 << 20));
        let s = wait_tail(began, Instant::now(), Duration::ZERO, &|id| id == 1, &|id| format!("key{id}"));
        assert!(s.contains("[0x1 key1 queued ") && !s.contains("key2"), "{s}");
        let beside: u64 = s.split(" ms beside a save's copy").next().unwrap().rsplit(' ').next().unwrap().parse().unwrap();
        assert!(beside >= 55, "{s}");
        let lines = present();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("(test): copied out of the driver from ") && lines[0].contains(", 0 major faults)") && lines[0].ends_with("; 1.0 MB"), "{}", lines[0]);
        assert!(present().is_empty());
        // A copy that failed ends too: nothing stays marked as running.
        assert_eq!(save("test", || 0, || Err::<Vec<u8>, _>("no".to_string()), |_| Ok(())), Err("no".into()));
        assert!(log().copies.iter().all(|c| c.to.is_some()));
        assert!(present()[0].ends_with("; failed: no"));
    }
}

//! When the renderer waited for pipelines, what each of them cost, and whether a save of the pipeline
//! cache was copying meanwhile.
//!
//! The driver holds the cache's lock while `vkGetPipelineCacheData` copies it (Mesa
//! `vk_common_GetPipelineCacheData`), and making a pipeline looks up and inserts under the same lock: a draw
//! that needs a new pipeline during a save may wait for the whole copy. These lines show whether it does: one
//! per save and one per present that waited [`LOG_WAIT`] or more, both in ms since the backend's start, so
//! they can be laid over each other.
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A present's waits are logged from here, taken together: one frame at 30 fps.
pub(crate) const LOG_WAIT: Duration = Duration::from_micros(33_300);
/// Pipelines named in a wait's line, the longest on a worker first.
const NAMED: usize = 6;
/// The newest makings kept between two presents.
const KEPT: usize = 512;
/// The newest finished copies kept: a pipeline that waited for one may be done some frames later.
const COPIES: usize = 8;

/// One pipeline's making: queued, taken by a worker, given to the driver, done.
#[derive(Clone, Copy, Debug)]
struct Made {
    id: u64,
    queued: Instant,
    taken: Instant,
    /// `None`: it never reached the driver (its SPIR-V could not be read or made a module of).
    driver: Option<Instant>,
    done: Instant,
}

/// Save `n`'s copy out of the driver; `to` is `None` while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Copy {
    n: u64,
    from: Instant,
    to: Option<Instant>,
}

struct Log {
    made: std::collections::VecDeque<Made>,
    /// The newest copies, the one running among them.
    copies: std::collections::VecDeque<Copy>,
    saves: u64,
    /// Lines for the next present.
    lines: Vec<String>,
    /// Pipelines a draw asked for since the last present: a build ahead is kept only if one of them.
    asked: std::collections::BTreeSet<u64>,
    /// Makings pushed out by newer ones since the last present.
    pushed: u64,
}

impl Log {
    const fn new() -> Log {
        Log { made: std::collections::VecDeque::new(), copies: std::collections::VecDeque::new(), saves: 0, lines: Vec::new(), asked: std::collections::BTreeSet::new(), pushed: 0 }
    }

    /// Keeps a making for the next wait's line. A build ahead no draw asked for by its end is not kept: at the
    /// menu thousands of them would push out the pipeline a draw waits for (Fable M3, 12-15).
    fn keep(&mut self, m: Made, ahead: bool) {
        if ahead && !self.asked.contains(&m.id) {
            return;
        }
        if self.made.len() == KEPT {
            self.made.pop_front();
            self.pushed += 1;
        }
        self.made.push_back(m);
    }
}

static LOG: Mutex<Log> = Mutex::new(Log::new());
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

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

/// Runs `make` on a worker, which took the job for `id` (queued at `queued`) just now; `ahead`: a build
/// ahead, kept only if a draw asked for it ([`asked`]). Not for the store's warm-up pipelines: no draw waits
/// for one, and thousands of them would push the others out.
pub fn making<R>(id: u64, queued: Instant, ahead: bool, make: impl FnOnce() -> R) -> R {
    let taken = Instant::now();
    DRIVER.set(None);
    let r = make();
    let m = Made { id, queued, taken, driver: DRIVER.take(), done: Instant::now() };
    log().keep(m, ahead);
    r
}

/// A draw asked for pipeline `id`, which is not made yet (the renderer's thread).
pub fn asked(id: u64) {
    log().asked.insert(id);
}

/// Ends its save's copy when dropped, a panic in the driver call included: a copy left open would count
/// beside every later wait.
struct Copying(u64);

impl Drop for Copying {
    fn drop(&mut self) {
        let now = Instant::now();
        if let Some(c) = log().copies.iter_mut().find(|c| c.n == self.0) {
            c.to = Some(now);
        }
    }
}

/// A save of the cache, on the thread that does it: `copy` takes the bytes out of the driver, `write` puts
/// them into the file. Its line is logged at the next present.
pub fn save<D: AsRef<[u8]>>(why: &str, faults: impl Fn() -> i64, copy: impl FnOnce() -> Result<D, String>, write: impl FnOnce(&[u8]) -> Result<(), String>) -> Result<usize, String> {
    let (from, f0) = (Instant::now(), faults());
    let copying = {
        let mut l = log();
        l.saves += 1;
        let n = l.saves;
        if l.copies.len() == COPIES {
            l.copies.pop_front();
        }
        l.copies.push_back(Copy { n, from, to: None });
        Copying(n)
    };
    let data = copy();
    let (n, to) = (copying.0, Instant::now());
    drop(copying);
    let major = faults() - f0;
    let (r, file) = match &data {
        Ok(d) => (write(d.as_ref()).map(|()| d.as_ref().len()), format!("file {} ms; ", to.elapsed().as_millis())),
        Err(e) => (Err(e.clone()), String::new()),
    };
    let size = match &r {
        Ok(b) => format!("{:.1} MB", *b as f64 / 1048576.0),
        Err(e) => format!("failed: {e}"),
    };
    let line = format!("vkback live: pipeline cache save {n} ({why}): copied out of the driver from {} to {} ms ({} ms, {major} major faults), {file}{size}", at(from), at(to), (to - from).as_millis());
    log().lines.push(line);
    r
}

/// The part of `from..to` in which a copy ran (two at once count once).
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

/// One waited-for pipeline: its time in the queue, before the driver (SPIR-V read and patched, modules
/// made), in the driver, and when it was done.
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

/// The renderer's waits for pipelines since the last present. Only the waits: the rest of that frame is not
/// in them.
#[derive(Default)]
pub(crate) struct Waits {
    /// Each draw's wait, in order.
    spans: Vec<(Instant, Instant)>,
    /// The part spent on shaders being translated (or a rectangle stage being made).
    pub(crate) translating: Duration,
}

impl Waits {
    /// A draw's wait is over.
    pub(crate) fn add(&mut self, from: Instant, to: Instant) {
        self.spans.push((from, to));
    }

    pub(crate) fn total(&self) -> Duration {
        self.spans.iter().map(|(a, b)| *b - *a).sum()
    }

    /// The end of these waits' line, for the pipelines `wanted` (`key` names one), and the pipelines it
    /// names, in its order: the rest of the line names the same ones (Fable M2, 12-15).
    pub(crate) fn tail(&self, wanted: &dyn Fn(u64) -> bool, key: &dyn Fn(u64) -> String) -> (String, Vec<u64>) {
        let (made, copies, pushed) = {
            let l = log();
            (l.made.iter().filter(|m| wanted(m.id)).copied().collect(), l.copies.iter().copied().collect::<Vec<_>>(), l.pushed)
        };
        self.tail_of(made, &copies, pushed, key)
    }

    fn tail_of(&self, mut made: Vec<Made>, copies: &[Copy], pushed: u64, key: &dyn Fn(u64) -> String) -> (String, Vec<u64>) {
        made.sort_by_key(|m| (std::cmp::Reverse(m.done - m.taken), m.id));
        let (from, to) = (self.spans.first().map_or(0, |s| at(s.0)), self.spans.last().map_or(0, |s| at(s.1)));
        let beside: Duration = self.spans.iter().map(|(a, b)| copied(copies, *a, *b)).sum();
        let mut s = format!("; {} waits from {from} to {to} ms, {} ms in all, translating {} ms, {} ms beside a save's copy", self.spans.len(), self.total().as_millis(), self.translating.as_millis(), beside.as_millis());
        if pushed > 0 {
            s.push_str(&format!(" ({pushed} makings pushed out of the log, the oldest)"));
        }
        for m in made.iter().take(NAMED) {
            s.push(' ');
            s.push_str(&named(m, copies, &key(m.id)));
        }
        if made.len() > NAMED {
            s.push_str(&format!(" and {} more", made.len() - NAMED));
        }
        (s, made.iter().take(NAMED).map(|m| m.id).collect())
    }
}

/// At a present, after its wait is logged: the saves' lines; the makings so far are no later present's.
pub(crate) fn present() -> Vec<String> {
    let mut l = log();
    l.made.clear();
    l.asked.clear();
    l.pushed = 0;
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
        let c = |a, b: Option<u64>| Copy { n: 0, from: ms(t, a), to: b.map(|b| ms(t, b)) };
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
        let s = named(&m, &[Copy { n: 1, from: ms(t, 1), to: Some(ms(t, 900)) }], "ab12");
        assert!(s.starts_with("[0x10 ab12 queued 2 read 3 driver 900 ms, done at "), "{s}");
        assert!(s.ends_with(", 895 ms of the driver's beside a save's copy]"), "{s}");
        let s = named(&Made { driver: None, ..m }, &[], "ab12");
        assert_eq!(s, "[0x10 ab12 queued 2 read 903 ms, never given to the driver]");
    }

    /// Fable M2: the line names the longest makings first, whatever their ids, and says which it named.
    #[test]
    fn the_line_names_the_longest_makings_and_says_which() {
        let t = Instant::now();
        // Ten makings; the slowest has the highest id.
        let made: Vec<Made> = (1..=10).map(|id| Made { id, queued: t, taken: t, driver: Some(t), done: ms(t, if id == 10 { 900 } else { id }) }).collect();
        let w = Waits::default();
        let (s, ids) = w.tail_of(made, &[], 0, &|id| format!("k{id}"));
        assert_eq!(ids, [10, 9, 8, 7, 6, 5], "{s}");
        assert!(s.contains("[0xa k10 ") && s.ends_with(" and 4 more"), "{s}");
        assert!(!s.contains("pushed out"), "{s}");
    }

    /// Fable M3: builds ahead nobody asked for do not push a draw's pipeline out; what is pushed out is counted.
    #[test]
    fn unasked_builds_ahead_push_nothing_out() {
        let t = Instant::now();
        let m = |id| Made { id, queued: t, taken: t, driver: Some(t), done: ms(t, 1) };
        let mut l = Log::new();
        l.asked.insert(1);
        l.keep(m(1), true);
        for id in 2..2002 {
            l.keep(m(id), true);
        }
        assert_eq!(l.made.iter().map(|m| m.id).collect::<Vec<_>>(), [1], "only the asked build ahead is kept");
        assert_eq!(l.pushed, 0);
        // Other makings are kept, the newest KEPT, and the oldest pushed out are counted and said.
        for id in 3000..3000 + KEPT as u64 + 5 {
            l.keep(m(id), false);
        }
        assert_eq!((l.made.len(), l.pushed), (KEPT, 6));
        let (s, _) = Waits::default().tail_of(l.made.iter().copied().collect(), &[], l.pushed, &|_| String::new());
        assert!(s.contains(" (6 makings pushed out of the log, the oldest)"), "{s}");
    }

    fn beside(s: &str) -> u64 {
        s.split(" ms beside a save's copy").next().unwrap().rsplit(' ').next().unwrap().parse().unwrap()
    }

    /// The whole way, on real threads. (The one test that uses the shared log.)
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
        let in_driver = Instant::now();
        for id in [1, 2] {
            making(id, Instant::now(), false, || {
                to_driver();
                std::thread::sleep(Duration::from_millis(5));
            });
        }
        assert_eq!(saver.join().unwrap(), Ok(1 << 20));
        // Two short waits in a long frame: only they count, not the copy beside the rest of the frame.
        let mut w = Waits::default();
        w.add(in_driver, ms(in_driver, 4));
        w.add(ms(in_driver, 10), ms(in_driver, 13));
        assert_eq!(w.total().as_millis(), 7);
        let key = |id: u64| format!("key{id}");
        let s = w.tail(&|id| id == 1, &key).0;
        assert!(s.contains("[0x1 key1 queued ") && !s.contains("key2"), "{s}");
        assert!(s.starts_with("; 2 waits from ") && s.contains(" 7 ms in all, translating 0 ms, 7 ms beside a save's copy"), "{s}");
        let mut whole = Waits::default();
        whole.add(began, Instant::now());
        assert!(beside(&whole.tail(&|_| false, &key).0) >= 55);
        let lines = present();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("(test): copied out of the driver from ") && lines[0].contains(", 0 major faults), file ") && lines[0].ends_with("; 1.0 MB"), "{}", lines[0]);
        assert!(present().is_empty());
        // After the present the makings are gone, the copy is not: a pipeline it held up may be done later.
        let s = whole.tail(&|_| true, &key).0;
        assert!(!s.contains("key1") && beside(&s) >= 55, "{s}");
        // A copy that failed, or panicked, ends too.
        assert_eq!(save("test", || 0, || Err::<Vec<u8>, _>("no".to_string()), |_| Ok(())), Err("no".into()));
        assert!(present()[0].ends_with(" major faults), failed: no"));
        std::thread::spawn(|| save("test", || 0, || -> Result<Vec<u8>, String> { panic!("expected: a test's panic") }, |_| Ok(()))).join().unwrap_err();
        assert_eq!(log().copies.len(), 3);
        assert!(log().copies.iter().all(|c| c.to.is_some()));
    }

    /// Whether the driver keeps a pipeline waiting while the cache is copied out: the same small pipeline
    /// made over and over, first alone, then beside copies of this machine's saved cache (only read). With
    /// the lock held over the copy, one making lasts about as long as a copy; without, all stay short.
    #[test]
    #[ignore = "needs the GPU's driver and a saved pipeline cache of 50 MB or more"]
    fn gpu_a_pipeline_made_beside_a_copy_waits_for_it() {
        use ash::vk;
        let d = crate::dev::Dev::new().expect("device");
        let path = crate::pipejob::cache_path(&unsafe { d.instance.get_physical_device_properties(d.phys) }).expect("cache path");
        let (cache, how) = crate::pipejob::load_cache(&d.dev, Some(&path), None);
        assert!(matches!(how, crate::pipejob::CacheLoad::Loaded(n) if n > 50 << 20), "{}: {how:?}", path.display());
        let code: Vec<u32> = include_bytes!(concat!(env!("OUT_DIR"), "/detile_rows.spv")).chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        unsafe {
            let m = d.dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).unwrap();
            let pr = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).offset(0).size(32)];
            let layout = d.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&pr), None).unwrap();
            let make = || {
                let t = Instant::now();
                let ci = vk::ComputePipelineCreateInfo::default().stage(vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(m).name(c"main")).layout(layout);
                let p = d.dev.create_compute_pipelines(cache, &[ci], None).unwrap()[0];
                let took = t.elapsed();
                d.dev.destroy_pipeline(p, None);
                took
            };
            make();
            let alone = (0..2000).map(|_| make()).max().unwrap();
            for round in 0..3 {
                let over = std::sync::atomic::AtomicBool::new(false);
                let (copy, bytes, longest, n) = std::thread::scope(|s| {
                    let saver = s.spawn(|| {
                        let t = Instant::now();
                        let b = d.dev.get_pipeline_cache_data(cache).unwrap().len();
                        let took = t.elapsed();
                        over.store(true, std::sync::atomic::Ordering::Release);
                        (took, b)
                    });
                    let (mut longest, mut n) = (Duration::ZERO, 0);
                    while !over.load(std::sync::atomic::Ordering::Acquire) {
                        longest = longest.max(make());
                        n += 1;
                    }
                    let (copy, bytes) = saver.join().unwrap();
                    (copy, bytes, longest, n)
                });
                eprintln!("round {round}: longest making alone {alone:?} (of 2000); a copy of {:.1} MB took {copy:?}, the longest of {n} makings beside it {longest:?}", bytes as f64 / 1048576.0);
                // First: a copy as short as a making says nothing about the lock.
                assert!(alone * 4 < copy, "the copy is too short to tell");
                assert!(longest * 2 > copy, "the driver did not keep the pipeline waiting");
            }
            d.dev.destroy_pipeline_layout(layout, None);
            d.dev.destroy_shader_module(m, None);
            d.dev.destroy_pipeline_cache(cache, None);
        }
    }
}

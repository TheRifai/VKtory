//! Build ahead: pipelines the title creates are built before a draw asks for them (ROADMAP M1
//! item 2, stage A), and the menu is held until they are (stage B). Off unless `VKB_BUILD_AHEAD=1`.
//!
//! Ported pieces (GPL-3.0-or-later, both projects' workspace `Cargo.toml` and GPL-3 text; see CREDITS.md):
//! - [`Book::finish`] is larp's `release_if_unasked` (gamingwithhomie/larp 19aaf0c by rtho782, larp
//!   #915; read at bf53ca5, `crates/larp-gpu/src/pipeline/make.rs:208-221`): a pipeline built ahead
//!   that no draw asked for while it was made is let go at once, and the choice is made under the
//!   lock a draw's ask takes, so an ask before the choice keeps it and an ask after finds it let go.
//!   Adapted: larp decides per shared pipeline under its queue lock; here per title object and
//!   request (`id`, `n`), under the book's own lock, and the let-go result is handed to the renderer
//!   while that lock is held, so a draw that finds it let go can take it at once ([`Ask::Released`]).
//! - [`Hold`] and [`progress_line`] adapt takeone's start-screen hold and its counts (takeone
//!   VIctory-Native e36fd84 by takeone; read at 432032f, `crates/victory-gpu/src/pipeline/premake.rs`:
//!   `hold`, `held_for`, `progress`, `notice_lines`, `HOLD_EMPTY`, `hold_limit`). Not taken: its
//!   book file, its own makers and its kept-for-the-world map (our store, workers and warm-up list
//!   do those jobs: shaderstore.rs, pipejob.rs, warm.rs).
//!
//! What it does here: each pipeline the title creates whose key was not built ahead in this run is
//! queued ([`Ahead::created`]); at each present the renderer starts some of them on a third
//! worker queue, behind draws and the warm-up (`pipejob::Workers::send_idle`), with no
//! `VkPipelineCache` (RADV's own device and disk caches keep the result; our cache file only
//! grows). Up to [`MENU_BUDGET`] of renderer time a present while a frame has under [`MENU_DRAWS`]
//! draws (menu, loading screens), [`WORLD_BUDGET`] in the world. Entries whose shaders are still
//! translating are parked for [`PARK_FRAMES`] presents, not tried again at every present, and then
//! join the back of the line. One is given up only when it has waited [`WAIT_LIMIT`] with no
//! translation job ending: on the first run after an update thousands of shaders are queued and the
//! last waits many minutes for its turn.
//!
//! Nothing starts, and the hold does not step, until the store's start read is in: it brings the
//! marks and the warm-up's list. Pipelines on that list are the warm-up's ([`Ahead::claim`]), also
//! those created before it came. A key is built once a run: a second object with it waits for the
//! first one's build and then leaves the line ([`Ahead::turn`]).
//! "Key" here is [`mark_key`]: on RADV, the pipeline's key without the depth bias numbers.
//!
//! The built mark: a pipeline let go is marked in the translations database (one per translator
//! key) under this driver's, its cache folder's and our recipe's name (`shaderdb::Write::Built`, marks.rs), and later runs read
//! the marks at their start (`shaderstore::read_start`) and do not build those again. The hold: the
//! title's input poll (victory-hle `gameinput`, PE side) asks [`hold_state`] through `OP_LIVE_HOLD`
//! and sees pads at rest and no keys while it is held.
//!
//! Not here (d.2 of `research/builds-deep-synthesis-20261207.md`): a stored list of every created
//! pipeline, so that the menu hold of a later run also covers the title's second batch (created
//! after Start); those are built ahead in the world (1 ms a present) in the run that meets them.
//!
//! Owner: pipelines build-ahead (M1 item 2). Reason: stages A and B behind a switch until their
//! gate (cold first run, second run into the boat, stall counts, A/B/B/A city70 + prison + boat).
//! Removal: the switch goes (on for good, or the code goes) when that gate is ruled on.
use crate::fx::{FxMap, FxSet};
use crate::pipejob::Done;
use crate::pipewait::{Being, NotMade};
use ash::vk;
use frame::objects::PipelineInfo;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A frame with fewer draws is the menu or a loading screen (play.sh counts the world from 1,000).
pub const MENU_DRAWS: u64 = 1000;
/// Renderer time a present for starting builds: at the menu and loading screens, and in the world.
pub const MENU_BUDGET: Duration = Duration::from_millis(25);
pub const WORLD_BUDGET: Duration = Duration::from_millis(1);
/// Presents a parked entry (shaders still translating) waits before it is tried again.
pub const PARK_FRAMES: u64 = 30;
/// An entry that has waited this long with no translation job ending is given up. Longer than
/// `pipewait::STUCK`: a pool thread takes its next job as it ends one, so after that long without
/// an end every busy thread is stuck, or the pool is idle and nothing the entry needs is coming.
pub const WAIT_LIMIT: Duration = Duration::from_secs(crate::pipewait::STUCK.as_secs() + 30);
const _: () = assert!(WAIT_LIMIT.as_secs() > crate::pipewait::STUCK.as_secs());
/// The hold ends this long after the last build ahead and the last draw's job are done
/// (takeone `HOLD_EMPTY`).
pub const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// The switches, read once at the live start (`init`); a value that does not parse stops the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switches {
    pub on: bool,
    pub hold: bool,
    pub hold_limit: Duration,
}

/// `VKB_BUILD_AHEAD` (`0`/`1`, default 0), `VKB_BUILD_AHEAD_HOLD` (`0`/`1`, default 0: hold the
/// menu, only with the first) and `VKB_BUILD_AHEAD_HOLD_S` (whole seconds, default 1800: the
/// longest hold, as takeone's `VICTORY_PIPELINE_PREMAKE_HOLD_S`).
pub fn parse(on: Option<&str>, hold: Option<&str>, limit: Option<&str>) -> Result<Switches, String> {
    let flag = |name: &str, v: Option<&str>| match v {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(v) => Err(format!("{name}={v:?}: must be 0 or 1")),
    };
    let on = flag("VKB_BUILD_AHEAD", on)?;
    let hold = flag("VKB_BUILD_AHEAD_HOLD", hold)?;
    if hold && !on {
        return Err("VKB_BUILD_AHEAD_HOLD=1 needs VKB_BUILD_AHEAD=1".into());
    }
    let secs = match limit {
        None => 1800,
        Some(v) => v.parse::<u64>().map_err(|_| format!("VKB_BUILD_AHEAD_HOLD_S={v:?}: must be whole seconds"))?,
    };
    Ok(Switches { on, hold, hold_limit: Duration::from_secs(secs) })
}

/// The live start: the build-ahead state if `VKB_BUILD_AHEAD=1` (a bad value stops the start).
/// `marks`: the name of this run's marks (marks.rs), asked for only then.
pub fn init(marks: impl FnOnce() -> Result<String, String>) -> Option<Ahead> {
    let s = parse(crate::envc!("VKB_BUILD_AHEAD").ok(), crate::envc!("VKB_BUILD_AHEAD_HOLD").ok(), crate::envc!("VKB_BUILD_AHEAD_HOLD_S").ok()).unwrap_or_else(|e| panic!("{e}"));
    if !s.hold {
        HOLD_OVER.store(true, Relaxed);
    }
    let driver = s.on.then(marks).and_then(|m| m.map_err(|e| eprintln!("vkback: build ahead: no built marks read or kept in this run: {e}")).ok());
    Ahead::at_start(s, driver)
}

/// How long after a build its mark waits. The driver hands a finished build to Mesa's own threads, which write it to
/// the disk at the lowest priority (util/disk_cache.c), and the game's process ends without a word to us or to Mesa: a
/// mark stored at once could outlive a build that never reached the disk. A mark lost costs only another build ahead,
/// which the driver answers from its cache.
const SETTLE: Duration = Duration::from_secs(30);

// ---- the book: jobs on the workers, and the choice to let one go (larp `release_if_unasked`) ----

/// What a draw (or the warm-up) that wants a pipeline being made learns from the book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Not a build ahead (or no longer one): as before.
    NotAhead,
    /// Built ahead and not done: kept for the asker, who waits for it as for any job.
    InFlight,
    /// Over before anybody asked: built and let go, or failed. Its result is in the workers' done
    /// list: taken, then made (again).
    Released,
}

struct Entry {
    n: u64,
    asked: bool,
    /// Over, unasked: its result is in the done list.
    released: bool,
    /// Over because the driver refused it ([`Book::failed_unasked`]).
    failed: bool,
}

/// Counts since the start: `started == released + kept + failed + gone + in flight`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub started: u64,
    pub released: u64,
    pub kept: u64,
    pub failed: u64,
    pub gone: u64,
}

#[derive(Default)]
struct Inner {
    jobs: FxMap<u64, Entry>,
    counts: Counts,
}

/// Build-ahead jobs on the workers, shared by the renderer (start, ask) and the workers (finish).
#[derive(Default)]
pub struct Book {
    inner: Mutex<Inner>,
}

impl Book {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Request `n` for object `id` goes to the workers as a build ahead (before it is sent).
    pub fn start(&self, id: u64, n: u64) {
        let mut b = self.lock();
        // An older request for the same object (made again by the title): its result is stale.
        let old = b.jobs.insert(id, Entry { n, asked: false, released: false, failed: false });
        b.counts.gone += u64::from(old.is_some_and(|o| !o.released));
        b.counts.started += 1;
    }

    /// The renderer wants object `id`, whose request `n` is being made: kept if it is a build
    /// ahead still on the workers.
    pub fn ask(&self, id: u64, n: u64) -> Ask {
        let mut b = self.lock();
        let Some(e) = b.jobs.get_mut(&id) else { return Ask::NotAhead };
        if e.n != n {
            let counted = e.released;
            b.jobs.remove(&id);
            b.counts.gone += u64::from(!counted);
            return Ask::NotAhead;
        }
        if e.released {
            // A failed one stays in the book until its result is taken (`failed_unasked`).
            if !e.failed {
                b.jobs.remove(&id);
            }
            return Ask::Released;
        }
        e.asked = true;
        Ask::InFlight
    }

    /// A worker made request `n` for `id` (`r`). Unasked and made: let go now (`destroy`), and the
    /// renderer gets a null pipeline ([`released`]); unasked and failed: the error, which is no
    /// draw's ([`Book::failed_unasked`]); asked or not in the book: the result as it is. `push` hands the result over while the book is locked, so it is in the done list
    /// before an ask can see the choice.
    pub fn finish(&self, id: u64, n: u64, r: Result<vk::Pipeline, String>, destroy: impl FnOnce(vk::Pipeline), push: impl FnOnce(Done)) {
        let mut b = self.lock();
        let (asked, ours) = match b.jobs.get(&id) {
            Some(e) if e.n == n && !e.released => (e.asked, true),
            _ => (false, false),
        };
        match r {
            Ok(p) if ours && !asked && p != vk::Pipeline::null() => {
                destroy(p);
                b.jobs.get_mut(&id).unwrap().released = true;
                b.counts.released += 1;
                push((id, n, Ok(vk::Pipeline::null())));
            }
            Err(e) if ours && !asked => {
                let j = b.jobs.get_mut(&id).unwrap();
                (j.released, j.failed) = (true, true);
                b.counts.failed += 1;
                push((id, n, Err(e)));
            }
            r => {
                if ours {
                    b.jobs.remove(&id);
                    if r.is_ok() { b.counts.kept += 1 } else { b.counts.failed += 1 }
                }
                push((id, n, r));
            }
        }
    }

    /// The renderer took the let-go result of request `n` for `id`.
    pub fn collected(&self, id: u64, n: u64) {
        let mut b = self.lock();
        if b.jobs.get(&id).is_some_and(|e| e.n == n && e.released) {
            b.jobs.remove(&id);
        }
    }

    /// The renderer took a failed result of request `n` for `id`: whether no draw had asked for it
    /// when it failed. Then the failure is not the pipeline's answer for the run: its first draw makes
    /// it itself, and only that result counts (a failure met while 80,000 are being built, memory
    /// for one, must not drop every later draw of the pipeline).
    pub fn failed_unasked(&self, id: u64, n: u64) -> bool {
        let mut b = self.lock();
        let ours = b.jobs.get(&id).is_some_and(|e| e.n == n && e.failed);
        if ours {
            b.jobs.remove(&id);
        }
        ours
    }

    /// The title released object `id`.
    pub fn gone(&self, id: u64) {
        let mut b = self.lock();
        if let Some(e) = b.jobs.remove(&id)
            && !e.released
        {
            b.counts.gone += 1;
        }
    }

    /// Whether `id`'s build is in the book: on the workers, or let go and not collected yet.
    pub fn holds(&self, id: u64) -> bool {
        self.lock().jobs.contains_key(&id)
    }

    pub fn counts(&self) -> Counts {
        self.lock().counts
    }

    /// Jobs on the workers (queued or being made), not counting let-go results not taken yet.
    pub fn in_flight(&self) -> usize {
        self.lock().jobs.values().filter(|e| !e.released).count()
    }
}

/// Whether a worker's result is a pipeline built ahead and let go ([`Book::finish`]).
pub fn released(r: &Result<vk::Pipeline, String>) -> bool {
    matches!(r, Ok(p) if *p == vk::Pipeline::null())
}

/// Why an entry was given up ("not startable").
#[derive(Debug, Clone, PartialEq)]
enum GiveUp {
    /// Still being made after [`WAIT_LIMIT`] with no translation job ending.
    Waited,
    /// Its translation job runs past `pipewait::STUCK`.
    Stuck,
    /// The start failed: the reason.
    Failed(String),
    /// Its key or its description is gone: not expected.
    Lost,
}

/// The given up entries by cause, and the first failure's reason.
#[derive(Debug, Default)]
struct GivenUp {
    waited: u64,
    stuck: u64,
    failed: u64,
    lost: u64,
    first: Option<String>,
}

// ---- the hold and its counts (takeone `premake.rs`) ----

static HOLDING: AtomicBool = AtomicBool::new(false);
/// No hold in this run any more (switch off, hold over, or the world showed first).
static HOLD_OVER: AtomicBool = AtomicBool::new(false);

/// Whether the title's input is to be held now (stage B): set while the menu waits for the builds.
pub fn holding_input() -> bool {
    HOLDING.load(Relaxed)
}

/// The device is lost: no present steps the hold any more, so the title gets its input back for good.
pub fn device_lost() {
    HOLDING.store(false, Relaxed);
    HOLD_OVER.store(true, Relaxed);
}

/// For the PE side's input poll (`OP_LIVE_HOLD`): 1 held, 0 not now, 2 never again in this run.
pub fn hold_state() -> u8 {
    if HOLDING.load(Relaxed) {
        1
    } else if HOLD_OVER.load(Relaxed) {
        2
    } else {
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldEnd {
    /// Nothing left to build and no draw's job queued for [`HOLD_EMPTY`].
    Done,
    /// Held as long as allowed (`VKB_BUILD_AHEAD_HOLD_S`): the rest go on being built.
    TimedOut,
    /// The world showed meanwhile (no hold in the world).
    World,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HoldStep {
    Nothing,
    Began,
    Ended { end: HoldEnd, held: Duration },
}

/// The menu hold: once per run, only before the world shows.
#[derive(Debug)]
pub struct Hold {
    on: bool,
    limit: Duration,
    began: Option<Instant>,
    empty_since: Option<Instant>,
    over: bool,
    pub held: Duration,
}

impl Hold {
    pub fn new(on: bool, limit: Duration) -> Hold {
        Hold { on, limit, began: None, empty_since: None, over: false, held: Duration::ZERO }
    }

    pub fn holding(&self) -> bool {
        self.began.is_some() && !self.over
    }

    /// No hold any more in this run (or none was ever allowed).
    pub fn over(&self) -> bool {
        !self.on || self.over
    }

    /// At a present: `at_menu` (a frame under [`MENU_DRAWS`]), `left` builds not done (queued,
    /// parked or on the workers), `urgent` draw jobs queued.
    pub fn step(&mut self, now: Instant, at_menu: bool, left: usize, urgent: usize) -> HoldStep {
        if !self.on || self.over {
            return HoldStep::Nothing;
        }
        let Some(began) = self.began else {
            if !at_menu {
                self.over = true;
            } else if left > 0 {
                self.began = Some(now);
                return HoldStep::Began;
            }
            return HoldStep::Nothing;
        };
        let end = if !at_menu {
            Some(HoldEnd::World)
        } else if left == 0 && urgent == 0 {
            (now.duration_since(*self.empty_since.get_or_insert(now)) >= HOLD_EMPTY).then_some(HoldEnd::Done)
        } else {
            self.empty_since = None;
            None
        };
        let end = end.or_else(|| (now.duration_since(began) >= self.limit).then_some(HoldEnd::TimedOut));
        match end {
            Some(end) => {
                self.over = true;
                self.held = now.duration_since(began);
                HoldStep::Ended { end, held: self.held }
            }
            None => HoldStep::Nothing,
        }
    }
}

/// The counts line (takeone `notice_lines`, one line for the log and the panel): done of total,
/// the share, and once 50 are done the time left at the pace so far.
pub fn progress_line(done: u64, total: u64, elapsed: Duration, holding: bool) -> String {
    let percent = (done.min(total) * 100).checked_div(total).unwrap_or(100);
    let mut s = format!("build ahead {done} / {total} ({percent} %)");
    if done >= 50 && done < total {
        let left = elapsed.as_secs_f64() / done as f64 * (total - done) as f64;
        s += &if left >= 60.0 { format!(", about {} min left", (left / 60.0).ceil() as u64) } else { format!(", about {} s left", left.ceil() as u64) };
    }
    if holding {
        s += ", menu held";
    }
    s
}

// ---- the renderer's part ----

/// What to do with an object whose turn has come ([`Ahead::turn`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Build,
    /// Not ours any more (counted): a draw or the warm-up has it, or it has no key.
    Elsewhere,
    /// Its key was built in this run or an earlier one, or its build failed in this one (counted).
    Built,
    /// Its key is being built for another object: later, without using up a try.
    Wait,
}

/// Whether any of the three depth bias numbers is not zero.
pub(crate) fn biased(g: &frame::gfx::GraphicsState) -> bool {
    g.depth_bias != 0 || g.depth_bias_clamp.to_bits() != 0 || g.slope_scaled_bias.to_bits() != 0
}

/// The key build-ahead goes by (the line, the marks): the pipeline's own key (`warm::key`, here
/// `own`) with the three depth bias numbers taken as zero. They are static state in our Vulkan
/// pipeline, but RADV leaves them out of what it hashes and compiles (`radv_graphics_pipeline_hash`,
/// Mesa 26.3.1, not the enable bit either), so one build fills the driver's cache for every value.
/// The title computes them at run time (shadow passes): with them in the key, a run with new values
/// built thousands again.
///
/// A fact about one driver, so only where `radv`; elsewhere the pipeline's own key. Shown on the
/// GPU by `pipejob::tests::radv_does_not_hash_depth_bias`, to run again after every Mesa update.
pub(crate) fn mark_key(info: &PipelineInfo, shaders: &[(String, String)], own: [u8; 16], radv: bool) -> [u8; 16] {
    let Some(g) = info.graphics.as_deref() else { return own };
    if !radv || !biased(g) {
        return own;
    }
    let mut g = g.clone();
    (g.depth_bias, g.depth_bias_clamp, g.slope_scaled_bias) = (0, 0.0, 0.0);
    let plain = PipelineInfo { graphics: Some(Box::new(g)), ..info.clone() };
    crate::warm::key(&plain, shaders).unwrap_or(own)
}

/// The renderer's build-ahead state (live, `VKB_BUILD_AHEAD=1`).
pub struct Ahead {
    pub book: Arc<Book>,
    /// Objects to start, with since when each has been waiting (`None`: never parked for it).
    todo: VecDeque<(u64, Option<Instant>)>,
    /// Shaders still translating: (object, waiting since, present to try again at).
    parked: Vec<(u64, Option<Instant>, u64)>,
    keys: FxMap<u64, [u8; 16]>,
    /// What the title created, until the build is started (the backend's object is made at the
    /// first use: the start puts it in as the warm-up does, `warm_inserted`).
    infos: FxMap<u64, PipelineInfo>,
    /// Keys built ahead by this translator and driver: in this run, and in earlier runs as the
    /// store's `built` table says (`loaded`). The mark is written a while after a build is let go (`settling`).
    built: FxSet<[u8; 16]>,
    /// marks.rs: what the mark stands for; `None`: no marks.
    pub driver: Option<String>,
    /// Keys built in this run whose mark is not stored yet, with when the build was let go ([`SETTLE`]).
    settling: VecDeque<(Instant, [u8; 16])>,
    pub hold: Hold,
    listed: u64,
    /// Created again with a key built ahead already, and given up (parked too often or failed to start).
    pub skipped_built: u64,
    pub skipped: u64,
    /// `skipped` by cause.
    why: GivenUp,
    /// `xlate::ENDED` as last read, and when it was last seen to have moved.
    ended: u64,
    moved: Option<Instant>,
    /// Left to someone else: a draw or the warm-up had the object (made, being made or failed)
    /// by the time its turn came. Done, as far as the counts go.
    taken: u64,
    /// The store's start read is not in: nothing starts and the hold does not step. It brings both
    /// the marks (else a pipeline an earlier run built is built again) and the warm-up's list
    /// (else a pipeline of the warm-up is built here too, and let go).
    waiting: bool,
    /// Left to the warm-up when its list came ([`Ahead::claim`]).
    claimed: u64,
    /// Keys whose build was started in this run, with the object it was started for.
    started: FxMap<[u8; 16], u64>,
    began: Option<Instant>,
    last_draws: u64,
    /// The device's driver is RADV ([`mark_key`]).
    pub radv: bool,
    /// Pipelines the title created whose mark key is not their own (depth bias).
    with_bias: u64,
    /// Keys whose build was let go in this run (`built` also has earlier runs' marks).
    let_go: FxSet<[u8; 16]>,
    /// Keys whose build failed in this run with no draw asking: not tried again for another object.
    failed: FxSet<[u8; 16]>,
    /// Objects left out because their key is one of those.
    skipped_failed: u64,
}

impl Ahead {
    pub fn new(s: Switches) -> Ahead {
        Ahead {
            book: Arc::default(),
            todo: VecDeque::new(),
            parked: vec![],
            keys: FxMap::default(),
            infos: FxMap::default(),
            built: FxSet::default(),
            driver: None,
            settling: VecDeque::new(),
            hold: Hold::new(s.hold, s.hold_limit),
            listed: 0,
            skipped_built: 0,
            skipped: 0,
            why: GivenUp::default(),
            ended: 0,
            moved: None,
            taken: 0,
            waiting: false,
            claimed: 0,
            started: FxMap::default(),
            began: None,
            last_draws: 0,
            radv: false,
            with_bias: 0,
            let_go: FxSet::default(),
            failed: FxSet::default(),
            skipped_failed: 0,
        }
    }

    /// The state at the start of a live run, if building ahead: waiting for the start read, with
    /// or without marks.
    fn at_start(s: Switches, driver: Option<String>) -> Option<Ahead> {
        s.on.then(|| Ahead { waiting: true, driver, ..Ahead::new(s) })
    }

    /// Whether builds may start at this present.
    fn may_start(&self) -> bool {
        !self.waiting
    }

    /// The start read did not finish: no marks and no warm-up list in this run.
    fn no_read(&mut self) {
        self.waiting = false;
    }

    /// The hold's step at a present: not while waiting for the start read.
    fn step_hold(&mut self, now: Instant, at_menu: bool, urgent: usize) -> HoldStep {
        if self.waiting {
            return HoldStep::Nothing;
        }
        let left = self.left();
        self.hold.step(now, at_menu, left, urgent)
    }

    /// The warm-up's list came and takes these objects: they leave the line and the total.
    pub fn claim(&mut self, ids: &[u64]) {
        let ids: FxSet<u64> = ids.iter().copied().filter(|id| self.keys.contains_key(id)).collect();
        if ids.is_empty() {
            return;
        }
        let n = self.drop_unstarted(|id| ids.contains(id));
        self.claimed += n;
        self.listed -= n;
        for id in &ids {
            self.keys.remove(id);
            self.infos.remove(id);
        }
    }

    /// Takes the entries `out` names from the queued and the parked ones. How many.
    fn drop_unstarted(&mut self, out: impl Fn(&u64) -> bool) -> u64 {
        let before = self.todo.len() + self.parked.len();
        self.todo.retain(|(id, _)| !out(id));
        self.parked.retain(|(id, ..)| !out(id));
        (before - self.todo.len() - self.parked.len()) as u64
    }

    /// `id`'s turn has come: what to do with it. `built`, `making` and `failed` are the renderer's
    /// own maps by object: an object in one of them is a draw's or the warm-up's.
    fn turn<B, M, F, S: std::hash::BuildHasher, T: std::hash::BuildHasher, U: std::hash::BuildHasher>(
        &mut self,
        id: u64,
        built: &std::collections::HashMap<u64, B, S>,
        making: &std::collections::HashMap<u64, M, T>,
        failed: &std::collections::HashMap<u64, F, U>,
    ) -> Turn {
        if built.contains_key(&id) || making.contains_key(&id) || failed.contains_key(&id) {
            self.done_with(id);
            self.taken += 1;
            return Turn::Elsewhere;
        }
        let Some(key) = self.keys.get(&id).copied() else {
            self.give_up(id, GiveUp::Lost);
            return Turn::Elsewhere;
        };
        // One build per key per run: another object's build of it is on the workers (wait for how
        // it ends) or has ended (let go, kept or failed: nothing left to do for this one).
        let other = self.started.get(&key).copied().filter(|&o| o != id);
        if self.built.contains(&key) || other.is_some_and(|o| !self.book.holds(o)) {
            self.done_with(id);
            *(if self.failed.contains(&key) { &mut self.skipped_failed } else { &mut self.skipped_built }) += 1;
            self.listed -= 1;
            return Turn::Built;
        }
        if other.is_some() {
            return Turn::Wait;
        }
        Turn::Build
    }

    /// `id`'s build is on the workers.
    fn sent(&mut self, id: u64) {
        if let Some(k) = self.keys.get(&id) {
            self.started.insert(*k, id);
        }
    }

    /// `id` could not be started.
    fn give_up(&mut self, id: u64, why: GiveUp) {
        self.done_with(id);
        self.skipped += 1;
        match why {
            GiveUp::Waited => self.why.waited += 1,
            GiveUp::Stuck => self.why.stuck += 1,
            GiveUp::Lost => self.why.lost += 1,
            GiveUp::Failed(e) => {
                self.why.failed += 1;
                self.why.first.get_or_insert(e);
            }
        }
    }

    /// At `now`: `ended` translation jobs have ended since the start.
    fn jobs_ended(&mut self, ended: u64, now: Instant) {
        if ended != self.ended {
            self.ended = ended;
            self.moved = Some(now);
        }
    }

    /// The start of `id`, waiting since `since` if parked before, gave `no` at `now`, present
    /// `frame`: the parked entry to try again, or `None` when it is given up (counted). The wait
    /// counts from the later of `since` and the last job's end: neither how often the entry was
    /// tried nor a quiet spell before it began to wait counts against it.
    fn not_made(&mut self, id: u64, since: Option<Instant>, now: Instant, frame: u64, no: NotMade) -> Option<(u64, Option<Instant>, u64)> {
        let why = match no {
            NotMade::Failed(e) => GiveUp::Failed(e),
            NotMade::Being(Being::Stuck) => GiveUp::Stuck,
            NotMade::Being(_) => {
                let since = since.unwrap_or(now);
                let from = self.moved.map_or(since, |m| m.max(since));
                if now.saturating_duration_since(from) < WAIT_LIMIT {
                    return Some((id, Some(since), frame + PARK_FRAMES));
                }
                GiveUp::Waited
            }
        };
        self.give_up(id, why);
        None
    }

    fn done_with(&mut self, id: u64) {
        self.keys.remove(&id);
        self.infos.remove(&id);
    }

    /// The title created pipeline object `id` with its own key `own`.
    pub fn title_created(&mut self, id: u64, own: [u8; 16], info: &PipelineInfo, shaders: &[(String, String)]) {
        let key = mark_key(info, shaders, own, self.radv);
        self.with_bias += u64::from(key != own);
        self.created(id, key, info.clone());
    }

    /// Where build ahead stands with object `id`, whose mark key is `key`, for the stall's line.
    pub fn standing(&self, id: u64, key: [u8; 16]) -> &'static str {
        if self.todo.iter().any(|(t, _)| *t == id) || self.parked.iter().any(|(t, ..)| *t == id) {
            "waiting"
        } else if self.let_go.contains(&key) {
            "let-go"
        } else if self.failed.contains(&key) {
            "failed"
        } else if self.built.contains(&key) {
            "marked"
        } else if self.started.get(&key) == Some(&id) {
            "building-or-kept"
        } else {
            "never"
        }
    }

    /// The title created pipeline object `id` with `key` (a key the warm-up's list does not have).
    pub fn created(&mut self, id: u64, key: [u8; 16], info: PipelineInfo) {
        if self.built.contains(&key) {
            self.skipped_built += 1;
            return;
        }
        self.keys.insert(id, key);
        self.infos.insert(id, info);
        self.todo.push_back((id, None));
        self.listed += 1;
    }

    /// Keys earlier runs built (the store's start read): objects queued or parked meanwhile with
    /// one of them leave the line. How many keys were read.
    pub fn loaded(&mut self, keys: Vec<[u8; 16]>) -> usize {
        let n = keys.len();
        self.waiting = false;
        self.built.extend(keys);
        let (built, keys_of) = (&self.built, &self.keys);
        let marked = |id: &u64| keys_of.get(id).is_some_and(|k| built.contains(k));
        let mut dropped = vec![];
        self.todo.retain(|(id, _)| {
            let m = marked(id);
            if m {
                dropped.push(*id);
            }
            !m
        });
        self.parked.retain(|(id, ..)| {
            let m = marked(id);
            if m {
                dropped.push(*id);
            }
            !m
        });
        for id in &dropped {
            self.keys.remove(id);
            self.infos.remove(id);
        }
        self.skipped_built += dropped.len() as u64;
        self.listed -= dropped.len() as u64;
        n
    }

    /// The title released object `id`.
    pub fn gone(&mut self, id: u64) {
        self.infos.remove(&id);
        if let Some(key) = self.keys.remove(&id) {
            // Not started yet: out of the total, which the book's `gone` does not do for it.
            self.listed -= self.drop_unstarted(|t| *t == id);
            // Its build was on the workers: another object with the key may build it.
            if self.started.get(&key) == Some(&id) && self.book.holds(id) {
                self.started.remove(&key);
            }
        }
        self.book.gone(id);
    }

    /// `id`'s build ahead was let go: its key is built (the key, if new, for the store's mark).
    pub fn released(&mut self, id: u64) -> Option<[u8; 16]> {
        let k = self.keys.remove(&id)?;
        self.let_go.insert(k);
        self.built.insert(k).then_some(k)
    }

    /// The keys whose marks may be stored now: let go [`SETTLE`] ago or longer.
    fn settled(&mut self, now: Instant) -> Vec<[u8; 16]> {
        let n = self.settling.iter().take_while(|(at, _)| now.saturating_duration_since(*at) >= SETTLE).count();
        self.settling.drain(..n).map(|(_, k)| k).collect()
    }

    /// `id`'s build ahead failed with no draw asking.
    fn build_failed(&mut self, id: u64) {
        if let Some(k) = self.keys.get(&id) {
            self.failed.insert(*k);
        }
        self.done_with(id);
    }

    /// Parked entries whose present has come go to the back of the line: in front they would keep
    /// new ones from their turn once there are more than a budget's worth of them.
    fn unpark(&mut self, frame: u64) {
        let mut i = 0;
        while i < self.parked.len() {
            if self.parked[i].2 <= frame {
                let (id, since, _) = self.parked.swap_remove(i);
                self.todo.push_back((id, since));
            } else {
                i += 1;
            }
        }
    }

    /// Builds not done: to start, parked, on the workers.
    pub fn left(&self) -> usize {
        self.todo.len() + self.parked.len() + self.book.in_flight()
    }

    pub fn report(&self) -> String {
        let c = self.book.counts();
        let done = c.released + c.kept + c.failed + self.skipped + self.taken;
        let elapsed = self.began.map_or(Duration::ZERO, |b| b.elapsed());
        let mut line = format!(
            "{}: {} let go, {} kept for draws, {} failed, {} not startable, {} gone, {} already built, {} parked, {} taken by draws or the warm-up, {} claimed by the warm-up, {} with depth bias",
            progress_line(done, self.listed.saturating_sub(c.gone), elapsed, self.hold.holding()),
            c.released,
            c.kept,
            c.failed,
            self.skipped,
            c.gone,
            self.skipped_built,
            self.parked.len(),
            self.taken,
            self.claimed,
            self.with_bias
        );
        if self.skipped > 0 {
            let w = &self.why;
            line += &format!("; not startable by cause: {} waited {} s with no translation job ending, {} stuck translation, {} failed, {} lost", w.waited, WAIT_LIMIT.as_secs(), w.stuck, w.failed, w.lost);
            if let Some(e) = &w.first {
                line += &format!(" (first: {e})");
            }
        }
        if self.skipped_failed > 0 {
            line += &format!("; {} more not built: their key's build failed", self.skipped_failed);
        }
        if !self.settling.is_empty() {
            line += &format!("; {} marks not stored yet", self.settling.len());
        }
        if self.waiting {
            line += ", waiting for the start read";
        }
        line
    }
}

impl crate::VulkanBackend {
    /// Live, at each present, after the warm-ups: starts builds ahead for up to the present's
    /// budget and steps the hold. Whether every worker should work (the menu has builds left).
    pub(crate) fn ahead_step(&mut self, log: &mut dyn FnMut(&str)) -> bool {
        let Some(a) = self.ahead.as_mut() else { return false };
        let at_menu = self.draws.saturating_sub(a.last_draws) < MENU_DRAWS;
        a.last_draws = self.draws;
        if !a.may_start() {
            return false;
        }
        let now = Instant::now();
        let marks = a.settled(now);
        if let (false, Some(driver)) = (marks.is_empty(), a.driver.clone()) {
            for key in marks {
                // For later runs: on the store's writer thread.
                if let Err(e) = self.cfg.tools.store(crate::shaderdb::Write::Built { key, driver: driver.clone() }) {
                    self.note("build ahead: mark not stored", || e);
                }
            }
        }
        let Some(a) = self.ahead.as_mut() else { return false };
        a.jobs_ended(crate::xlate::ENDED.load(Relaxed), now);
        a.unpark(self.frame_no);
        let budget = if at_menu { MENU_BUDGET } else { WORLD_BUDGET };
        let mut todo = std::mem::take(&mut a.todo);
        let mut parked = vec![];
        let began = crate::tick::Tick::now();
        while let Some((id, since)) = todo.pop_front() {
            if began.elapsed() > budget {
                todo.push_front((id, since));
                break;
            }
            let Some(a) = self.ahead.as_mut() else { break };
            match a.turn(id, &self.built, &self.making, &self.pipe_failed) {
                Turn::Build => {}
                Turn::Elsewhere => continue,
                Turn::Built => {
                    // Parked before, so in the backend's tables, and never used: out again.
                    if !self.built.contains_key(&id) && self.warm_inserted.remove(&id) {
                        self.pipelines.remove(&id);
                        self.warm_infos.remove(&id);
                    }
                    continue;
                }
                Turn::Wait => {
                    parked.push((id, since, self.frame_no + PARK_FRAMES));
                    continue;
                }
            }
            if !self.pipelines.contains_key(&id) {
                // Not used yet: in as the warm-up puts its pipelines in, so that the object's
                // making at the first use keeps what is built or being made (`create_object`).
                let found = self.ahead.as_mut().and_then(|a| Some((*a.keys.get(&id)?, a.infos.remove(&id)?)));
                let Some((k, info)) = found else {
                    if let Some(a) = self.ahead.as_mut() {
                        a.give_up(id, GiveUp::Lost);
                    }
                    continue;
                };
                // The warm-up's tables go by the pipeline's own key, not the mark's ([`mark_key`]).
                let own = crate::warm::key(&info, &self.cfg.shaders).unwrap_or(k);
                self.warm_infos.insert(id, (own, info.clone()));
                self.pipelines.insert(id, info);
                self.warm_inserted.insert(id);
            }
            let made = self.build_pipeline_lane(id, false, true);
            let Some(a) = self.ahead.as_mut() else { break };
            match made {
                Ok(()) => a.sent(id),
                Err(no) => parked.extend(a.not_made(id, since, now, self.frame_no, no)),
            }
        }
        let urgent = self.workers.as_ref().map_or(0, |w| w.queued().0);
        let a = self.ahead.as_mut().unwrap();
        a.began.get_or_insert_with(Instant::now);
        a.todo = todo;
        a.parked.extend(parked);
        let step = a.step_hold(Instant::now(), at_menu, urgent);
        let left = a.left();
        match step {
            HoldStep::Began => {
                HOLDING.store(true, Relaxed);
                log(&format!("vkback live: build ahead: menu held ({left} to build)"));
            }
            HoldStep::Ended { end, held } => {
                HOLDING.store(false, Relaxed);
                log(&format!("vkback live: build ahead: hold over ({end:?}) after {:.1} s; {}", held.as_secs_f64(), a.report()));
            }
            HoldStep::Nothing => {}
        }
        if a.hold.over() {
            HOLD_OVER.store(true, Relaxed);
        }
        at_menu && left > 0
    }

    /// A build ahead was let go by its worker (`Book::finish`): its layouts go, its key is built.
    pub(crate) fn ahead_released(&mut self, id: u64, n: u64, part: crate::PartPipe) {
        if let Some(a) = self.ahead.as_mut() {
            a.book.collected(id, n);
            if let (Some(key), true) = (a.released(id), a.driver.is_some()) {
                a.settling.push_back((Instant::now(), key));
            }
        }
        self.ahead_out(id, part);
    }

    /// A build ahead failed before any draw asked for it ([`Book::failed_unasked`]): no mark, and not
    /// in `pipe_failed`, so its first draw makes it itself.
    pub(crate) fn ahead_failed(&mut self, id: u64, e: &str, part: crate::PartPipe) {
        self.note("build ahead failed (made again at its first draw)", || format!("{id:#x}: {e}"));
        if let Some(a) = self.ahead.as_mut() {
            a.build_failed(id);
        }
        self.ahead_out(id, part);
    }

    /// The end of a build ahead nobody asked for: its layouts go, and its description.
    fn ahead_out(&mut self, id: u64, part: crate::PartPipe) {
        unsafe {
            self.d.dev.destroy_pipeline_layout(part.layout, None);
            self.d.dev.destroy_descriptor_set_layout(part.set2_layout, None);
        }
        // Not used yet: out again, so that 84,000 descriptions do not stay (made at the first use).
        if self.warm_inserted.remove(&id) {
            self.pipelines.remove(&id);
            self.warm_infos.remove(&id);
        }
    }

    /// The store's start read asks for the marks of this driver, when building ahead.
    pub fn ahead_driver(&self) -> Option<String> {
        self.ahead.as_ref().and_then(|a| a.driver.clone())
    }

    /// The start read's marks (`Ahead::loaded`); `None` when not building ahead.
    pub fn ahead_built(&mut self, keys: Vec<[u8; 16]>) -> Option<usize> {
        self.ahead.as_mut().map(|a| a.loaded(keys))
    }

    /// The start read did not finish ([`Ahead::no_read`]).
    pub fn ahead_no_read(&mut self) {
        if let Some(a) = self.ahead.as_mut() {
            a.no_read();
        }
    }

    /// The 5-second report's build-ahead line, when on.
    pub fn ahead_report(&self) -> Option<String> {
        self.ahead.as_ref().map(Ahead::report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;
    use std::sync::atomic::AtomicU64;

    fn info() -> PipelineInfo {
        PipelineInfo { shaders: vec![], graphics: None, graphics_bad: false }
    }

    fn pipe(n: u64) -> vk::Pipeline {
        vk::Pipeline::from_raw(n)
    }

    fn finish(b: &Book, id: u64, n: u64, r: Result<vk::Pipeline, String>) -> (Vec<Done>, bool) {
        let (mut out, mut destroyed) = (vec![], false);
        b.finish(id, n, r, |_| destroyed = true, |d| out.push(d));
        (out, destroyed)
    }

    /// larp's test `only_disk_warmed_unasked_pipelines_become_eligible_for_recreation`, in our terms.
    #[test]
    fn only_unasked_builds_are_let_go() {
        let b = Book::default();
        b.start(1, 10);
        let (out, destroyed) = finish(&b, 1, 10, Ok(pipe(5)));
        assert!(destroyed && released(&out[0].2), "unasked: let go, the renderer gets a null pipeline");
        assert_eq!(b.ask(1, 10), Ask::Released, "an ask after the choice finds it let go");
        assert_eq!(b.ask(1, 10), Ask::NotAhead, "and then it is an ordinary pipeline");

        b.start(2, 11);
        assert_eq!(b.ask(2, 11), Ask::InFlight);
        let (out, destroyed) = finish(&b, 2, 11, Ok(pipe(6)));
        assert!(!destroyed && out == [(2, 11, Ok(pipe(6)))], "asked: kept for the draw");

        b.start(3, 12);
        let (out, destroyed) = finish(&b, 3, 12, Err("no".into()));
        assert!(!destroyed && out == [(3, 12, Err("no".into()))], "a failure is reported as before");

        // A result of an older request (the object was made again) is handed on untouched.
        b.start(4, 13);
        b.start(4, 14);
        let (out, destroyed) = finish(&b, 4, 13, Ok(pipe(7)));
        assert!(!destroyed && out == [(4, 13, Ok(pipe(7)))]);
        b.gone(4);
        // Not a build ahead at all.
        let (out, destroyed) = finish(&b, 9, 1, Ok(pipe(8)));
        assert!(!destroyed && out == [(9, 1, Ok(pipe(8)))]);
        assert_eq!(b.ask(9, 1), Ask::NotAhead);
        let c = b.counts();
        assert_eq!(c, Counts { started: 5, released: 1, kept: 1, failed: 1, gone: 2 });
        assert_eq!(c.started, c.released + c.kept + c.failed + c.gone + b.in_flight() as u64, "every start is accounted for");
    }

    /// A build ahead that failed before anybody asked is not the pipeline's answer: a draw that comes
    /// before its result is taken is told to take it and make the pipeline itself, and the renderer
    /// learns that the failure was nobody's. Once a draw had asked, the failure is its answer.
    #[test]
    fn an_unasked_failure_is_not_the_draws_answer() {
        // Failed, then a draw asks before the result is taken.
        let b = Book::default();
        b.start(1, 10);
        let (out, _) = finish(&b, 1, 10, Err("no memory".into()));
        assert_eq!(out, [(1, 10, Err("no memory".into()))]);
        assert_eq!(b.ask(1, 10), Ask::Released, "the draw does not wait for, or get, this failure");
        assert!(b.failed_unasked(1, 10), "the result taken after the ask is still nobody's");
        assert!(!b.failed_unasked(1, 10) && !b.holds(1), "taken once");
        assert_eq!(b.ask(1, 10), Ask::NotAhead);

        // Failed and taken, with no draw yet.
        b.start(2, 11);
        finish(&b, 2, 11, Err("no".into()));
        assert_eq!(b.in_flight(), 0, "over: not on the workers");
        assert!(!b.failed_unasked(2, 99), "another request's result");
        assert!(b.failed_unasked(2, 11) && !b.holds(2));

        // Asked while on the workers: the draw's own failure.
        b.start(3, 12);
        assert_eq!(b.ask(3, 12), Ask::InFlight);
        finish(&b, 3, 12, Err("no".into()));
        assert!(!b.failed_unasked(3, 12));

        // Let go: not a failure. Never a build ahead: the same.
        b.start(4, 13);
        finish(&b, 4, 13, Ok(pipe(5)));
        assert!(!b.failed_unasked(4, 13) && b.holds(4), "still to be collected");
        assert!(!b.failed_unasked(9, 1));

        // The object went before its result was taken: counted once.
        b.start(5, 14);
        finish(&b, 5, 14, Err("no".into()));
        b.gone(5);
        assert!(!b.failed_unasked(5, 14));
        assert_eq!(b.counts(), Counts { started: 5, released: 1, kept: 0, failed: 4, gone: 0 });
    }

    /// An ask for a stale request (the title made the object again) is not a build ahead and
    /// does not keep the old job.
    #[test]
    fn a_stale_ask_is_not_ahead() {
        let b = Book::default();
        b.start(1, 1);
        assert_eq!(b.ask(1, 2), Ask::NotAhead);
        let (out, destroyed) = finish(&b, 1, 1, Ok(pipe(3)));
        assert!(!destroyed && out == [(1, 1, Ok(pipe(3)))], "its result goes on as a stale one (the renderer destroys it)");
    }

    /// The race larp's lock settles (risk named in the port table): a draw asks for a pipeline
    /// while its worker decides whether to let it go. Either the draw keeps it (the worker hands
    /// it over, nothing destroyed), or it was let go and its result is in the done list before
    /// the draw can see that, so the draw never waits for a result that will not come and never
    /// gets a destroyed pipeline. A quarter of the rounds force the draw first and a quarter the
    /// worker first, so both outcomes are checked however the threads are scheduled; the rest race.
    #[test]
    fn a_draw_racing_the_release_keeps_it_or_finds_it_let_go() {
        let (mut kept, mut let_go) = (0, 0);
        for round in 0..4000u64 {
            let b = Arc::new(Book::default());
            let done: Arc<Mutex<Vec<Done>>> = Arc::default();
            let destroyed = Arc::new(AtomicU64::new(0));
            b.start(round, 1);
            let go = Arc::new(std::sync::Barrier::new(2));
            let asked = Arc::new(std::sync::Barrier::new(2));
            let (draw_first, worker_first) = (round % 4 == 0, round % 4 == 1);
            let worker = {
                let (b, done, destroyed, go, asked) = (b.clone(), done.clone(), destroyed.clone(), go.clone(), asked.clone());
                std::thread::spawn(move || {
                    go.wait();
                    if draw_first {
                        asked.wait();
                    }
                    b.finish(round, 1, Ok(pipe(round + 1)), |p| destroyed.store(p.as_raw(), Relaxed), |d| done.lock().unwrap().push(d));
                })
            };
            go.wait();
            while worker_first && done.lock().unwrap().is_empty() {
                std::thread::yield_now();
            }
            if round % 4 == 2 {
                std::thread::yield_now();
            }
            let ask = b.ask(round, 1);
            let seen_at_ask = done.lock().unwrap().clone();
            if draw_first {
                asked.wait();
            }
            assert!(!draw_first || ask == Ask::InFlight, "round {round}: asked first, not kept");
            assert!(!worker_first || ask == Ask::Released, "round {round}: made first, not let go");
            worker.join().unwrap();
            let after = done.lock().unwrap().clone();
            match ask {
                Ask::InFlight => {
                    kept += 1;
                    assert_eq!(destroyed.load(Relaxed), 0, "round {round}: asked, then destroyed");
                    assert_eq!(after, [(round, 1, Ok(pipe(round + 1)))], "round {round}: the draw gets the pipeline");
                }
                Ask::Released => {
                    let_go += 1;
                    assert_eq!(destroyed.load(Relaxed), round + 1);
                    assert_eq!(seen_at_ask, [(round, 1, Ok(vk::Pipeline::null()))], "round {round}: let go, but its result was not in yet");
                }
                Ask::NotAhead => panic!("round {round}: a build ahead in flight was not in the book"),
            }
            let c = b.counts();
            assert_eq!(c.started, c.released + c.kept + c.failed + c.gone + b.in_flight() as u64);
        }
        assert!(kept >= 1000 && let_go >= 1000, "both orders seen ({kept} kept, {let_go} let go)");
    }

    #[test]
    fn switches_parse_or_stop_the_start() {
        assert_eq!(parse(None, None, None), Ok(Switches { on: false, hold: false, hold_limit: Duration::from_secs(1800) }));
        assert_eq!(parse(Some("1"), Some("1"), Some("60")), Ok(Switches { on: true, hold: true, hold_limit: Duration::from_secs(60) }));
        assert!(parse(Some("yes"), None, None).is_err());
        assert!(parse(None, Some("1"), None).is_err(), "a hold without the builds");
        assert!(parse(Some("1"), None, Some("1.5")).is_err());
    }

    /// takeone's hold: from the first build at the menu until nothing is left for HOLD_EMPTY, or
    /// the limit, or the world shows; once per run; never begun in the world.
    #[test]
    fn the_hold_ends_when_done_timed_out_or_in_the_world() {
        let t = Instant::now();
        let s = |x: u64| t + Duration::from_millis(x);
        let mut h = Hold::new(true, Duration::from_secs(60));
        assert_eq!(h.step(s(0), true, 0, 0), HoldStep::Nothing, "nothing to build: no hold");
        assert_eq!(h.step(s(10), true, 5, 0), HoldStep::Began);
        assert!(h.holding());
        assert_eq!(h.step(s(1000), true, 0, 1), HoldStep::Nothing, "a draw's job still queued");
        assert_eq!(h.step(s(2000), true, 0, 0), HoldStep::Nothing);
        assert_eq!(h.step(s(4000), true, 2, 0), HoldStep::Nothing, "more created: the empty clock starts again");
        assert_eq!(h.step(s(5000), true, 0, 0), HoldStep::Nothing);
        assert_eq!(h.step(s(8000), true, 0, 0), HoldStep::Ended { end: HoldEnd::Done, held: Duration::from_millis(7990) });
        assert!(!h.holding());
        assert_eq!(h.step(s(9000), true, 9, 0), HoldStep::Nothing, "once per run");

        let mut h = Hold::new(true, Duration::from_secs(60));
        assert_eq!(h.step(s(0), true, 9, 0), HoldStep::Began);
        assert_eq!(h.step(s(60_000), true, 9, 0), HoldStep::Ended { end: HoldEnd::TimedOut, held: Duration::from_secs(60) });

        let mut h = Hold::new(true, Duration::from_secs(60));
        assert_eq!(h.step(s(0), true, 9, 0), HoldStep::Began);
        assert_eq!(h.step(s(500), false, 9, 0), HoldStep::Ended { end: HoldEnd::World, held: Duration::from_millis(500) });

        let mut h = Hold::new(true, Duration::from_secs(60));
        assert_eq!(h.step(s(0), false, 9, 0), HoldStep::Nothing, "the world first: never held");
        assert_eq!(h.step(s(10), true, 9, 0), HoldStep::Nothing);

        let mut h = Hold::new(false, Duration::from_secs(60));
        assert_eq!(h.step(s(0), true, 9, 0), HoldStep::Nothing, "VKB_BUILD_AHEAD_HOLD=0");
    }

    #[test]
    fn the_counts_line() {
        assert_eq!(progress_line(0, 0, Duration::ZERO, false), "build ahead 0 / 0 (100 %)");
        assert_eq!(progress_line(10, 100, Duration::from_secs(1), true), "build ahead 10 / 100 (10 %), menu held");
        assert_eq!(progress_line(100, 1000, Duration::from_secs(10), false), "build ahead 100 / 1000 (10 %), about 2 min left");
        assert_eq!(progress_line(500, 1000, Duration::from_secs(10), false), "build ahead 500 / 1000 (50 %), about 10 s left");
        assert_eq!(progress_line(1000, 1000, Duration::from_secs(10), false), "build ahead 1000 / 1000 (100 %)");
    }

    /// Keys built ahead are not queued again when the title creates them again; released or
    /// parked objects leave the line when the title lets them go.
    #[test]
    fn the_line_of_builds() {
        let mut a = Ahead::new(parse(Some("1"), None, None).unwrap());
        a.created(1, [1; 16], info());
        a.created(2, [2; 16], info());
        a.parked.push((3, None, 40));
        a.keys.insert(3, [3; 16]);
        assert_eq!(a.left(), 3);
        a.released(1);
        a.created(4, [1; 16], info());
        assert_eq!((a.skipped_built, a.listed), (1, 2));
        a.gone(2);
        a.gone(3);
        assert_eq!(a.todo, [(1, None)]);
        assert!(a.parked.is_empty());
        let since = Some(Instant::now());
        a.parked.push((5, since, 40));
        a.unpark(39);
        assert_eq!(a.todo.len(), 1);
        a.unpark(40);
        assert_eq!(a.todo, [(1, None), (5, since)], "an unparked entry waits behind those in line");
    }

    /// Keys earlier runs marked leave the line when the start read brings them, and are not
    /// queued when created later; only a newly built key is handed out for the mark.
    #[test]
    fn marks_of_earlier_runs_are_not_built_again() {
        let mut a = Ahead::new(parse(Some("1"), None, None).unwrap());
        a.created(1, [1; 16], info());
        a.created(2, [2; 16], info());
        assert_eq!(a.loaded(vec![[1; 16], [9; 16]]), 2);
        assert_eq!(a.todo, [(2, None)]);
        assert_eq!((a.listed, a.skipped_built), (1, 1));
        a.created(3, [9; 16], info());
        assert_eq!((a.listed, a.skipped_built), (1, 2));
        assert_eq!(a.released(2), Some([2; 16]), "a new mark");
        a.created(4, [2; 16], info());
        assert_eq!(a.released(4), None, "not queued: nothing to mark");
    }

    /// Pipelines that differ only in the depth bias numbers are one build; anything else is not,
    /// and without bias the mark's key is the pipeline's own (marks written before stay good).
    #[test]
    fn depth_bias_numbers_are_left_out_of_the_marks_key() {
        let state = frame::gfx::GraphicsState::parse(&[0u8; 328 + 4 + 44 + 52 + 4 + 56]).unwrap();
        let shaders = vec![("pixel".to_string(), "aa".repeat(16))];
        let with = |bias: i32, clamp: f32, slope: f32, cull: u32| {
            let mut g = state.clone();
            (g.depth_bias, g.depth_bias_clamp, g.slope_scaled_bias, g.cull_mode) = (bias, clamp, slope, cull);
            let i = PipelineInfo { shaders: vec![("pixel".into(), 0)], graphics: Some(Box::new(g)), graphics_bad: false };
            let own = crate::warm::key(&i, &shaders).unwrap();
            assert_eq!(mark_key(&i, &shaders, own, false), own, "another driver: the own key");
            (mark_key(&i, &shaders, own, true), own)
        };
        let (plain, own) = with(0, 0.0, 0.0, 1);
        assert_eq!(plain, own);
        let (a, a_own) = with(-4, 0.0015, 1.13, 1);
        let (b, b_own) = with(-4, 0.00225, 2.08, 1);
        assert_ne!(a_own, b_own);
        assert_eq!((a, b), (plain, plain));
        assert_ne!(with(-4, 0.0015, 1.13, 2).0, plain, "other state still counts");
    }

    /// What a stall's line says of a pipeline, and the count of those the bias rule touches.
    #[test]
    fn where_a_pipeline_stands() {
        let mut a = queued(&[(1, 1), (2, 2), (3, 3)]);
        a.loaded(vec![[3; 16]]);
        a.sent(2);
        a.todo.retain(|(t, _)| *t != 2);
        assert_eq!((a.standing(1, [1; 16]), a.standing(2, [2; 16]), a.standing(3, [3; 16]), a.standing(9, [9; 16])), ("waiting", "building-or-kept", "marked", "never"));
        a.released(2);
        assert_eq!(a.standing(2, [2; 16]), "let-go");

        let mut g = frame::gfx::GraphicsState::parse(&[0u8; 328 + 4 + 44 + 52 + 4 + 56]).unwrap();
        g.slope_scaled_bias = 1.0;
        let i = PipelineInfo { shaders: vec![], graphics: Some(Box::new(g)), graphics_bad: false };
        let own = crate::warm::key(&i, &[]).unwrap();
        a.radv = true;
        a.title_created(7, own, &i, &[]);
        a.title_created(8, [8; 16], &info(), &[]);
        assert!(a.report().ends_with("1 with depth bias"), "{}", a.report());
    }

    fn on(hold: bool) -> Switches {
        Switches { on: true, hold, hold_limit: Duration::from_secs(60) }
    }

    /// A state past its start read, with these (object, key byte) pairs queued.
    fn queued(of: &[(u64, u8)]) -> Ahead {
        let mut a = Ahead::new(on(false));
        for &(id, k) in of {
            a.created(id, [k; 16], info());
        }
        a
    }

    type Maps = (std::collections::HashMap<u64, ()>, std::collections::HashMap<u64, ()>, std::collections::HashMap<u64, ()>);

    fn turn(a: &mut Ahead, id: u64, m: &Maps) -> Turn {
        a.todo.retain(|(t, _)| *t != id);
        a.turn(id, &m.0, &m.1, &m.2)
    }

    /// Marks that arrive late also take out what is parked (waiting on translation): rebuilding
    /// those was thousands of builds a run (gate B arms, 2026-12-07).
    #[test]
    fn late_marks_take_parked_entries_out_too() {
        let mut a = queued(&[(1, 1), (2, 2), (3, 3)]);
        let first = a.todo.pop_front().unwrap();
        a.parked.push((first.0, None, 30));
        a.loaded(vec![[1; 16], [2; 16]]);
        assert!(a.parked.is_empty());
        assert_eq!(a.todo, [(3, None)]);
        assert_eq!((a.listed, a.skipped_built, a.left()), (1, 2, 1));
        assert_eq!((a.keys.len(), a.infos.len()), (1, 1), "nothing kept of what left");
    }

    /// A mark waits until Mesa has surely written the build; what still waits when the run ends is never stored.
    #[test]
    fn a_mark_waits_for_the_disk() {
        let mut a = Ahead::new(Switches { on: true, hold: false, hold_limit: Duration::ZERO });
        let t = Instant::now();
        a.settling.extend([(t, [1; 16]), (t + Duration::from_secs(10), [2; 16])]);
        assert!(a.settled(t + SETTLE - Duration::from_millis(1)).is_empty());
        assert!(a.report().contains("2 marks not stored yet"), "{}", a.report());
        assert_eq!(a.settled(t + SETTLE), [[1; 16]]);
        assert_eq!(a.settled(t + SETTLE), [[0u8; 16]; 0], "once");
        assert_eq!(a.settled(t + SETTLE * 2), [[2; 16]]);
        assert!(!a.report().contains("not stored yet"));
    }

    /// Until the start read is in (with marks or without, or dead) nothing starts and the hold
    /// does not begin; the report says why.
    #[test]
    fn nothing_starts_before_the_start_read() {
        assert!(Ahead::at_start(Switches { on: false, ..on(false) }, None).is_none());
        for driver in [Some("gpu".to_string()), None] {
            for died in [false, true] {
                let mut a = Ahead::at_start(on(true), driver.clone()).unwrap();
                a.created(1, [1; 16], info());
                assert!(!a.may_start() && a.report().ends_with(", waiting for the start read"), "{}", a.report());
                assert_eq!(a.step_hold(Instant::now(), true, 0), HoldStep::Nothing);
                assert!(!a.hold.holding() && !a.hold.over());
                if died {
                    a.no_read();
                } else {
                    a.loaded(vec![]);
                }
                assert!(a.may_start() && !a.report().contains("waiting"), "{}", a.report());
                assert_eq!(a.step_hold(Instant::now(), true, 0), HoldStep::Began);
            }
        }
    }

    #[test]
    fn the_warm_ups_pipelines_leave_the_line_and_the_total() {
        let mut a = queued(&[(1, 1), (2, 2), (3, 3)]);
        a.parked.push((4, None, 30));
        a.keys.insert(4, [4; 16]);
        a.listed += 1;
        a.claim(&[2, 4, 9]);
        assert_eq!(a.todo, [(1, None), (3, None)]);
        assert!(a.parked.is_empty() && !a.keys.contains_key(&2) && !a.infos.contains_key(&2));
        assert_eq!((a.listed, a.claimed), (2, 2));
        assert!(a.report().contains("2 claimed by the warm-up"), "{}", a.report());
    }

    /// Two objects with one key: one build, whether the first is done or still on the workers.
    #[test]
    fn one_build_per_key() {
        let m = Maps::default();
        let mut a = queued(&[(1, 7), (2, 7), (3, 7), (4, 8), (5, 8)]);
        assert_eq!(turn(&mut a, 1, &m), Turn::Build);
        a.book.start(1, 10);
        a.sent(1);
        assert_eq!(turn(&mut a, 2, &m), Turn::Wait, "in flight for another object");
        finish(&a.book, 1, 10, Ok(pipe(5)));
        assert_eq!(turn(&mut a, 2, &m), Turn::Wait, "let go, not collected yet");
        a.book.collected(1, 10);
        assert_eq!(a.released(1), Some([7; 16]));
        assert_eq!(turn(&mut a, 2, &m), Turn::Built);
        a.created(6, [7; 16], info());
        assert_eq!((turn(&mut a, 3, &m), a.skipped_built), (Turn::Built, 3), "and 6 was never listed");
        // A build a draw kept is that key's build too.
        assert_eq!(turn(&mut a, 4, &m), Turn::Build);
        a.book.start(4, 11);
        a.sent(4);
        a.book.ask(4, 11);
        finish(&a.book, 4, 11, Ok(pipe(6)));
        assert_eq!(turn(&mut a, 5, &m), Turn::Built);
        // A failed build is not tried again for another object, and is not called built.
        a.created(9, [6; 16], info());
        a.created(10, [6; 16], info());
        assert_eq!(turn(&mut a, 9, &m), Turn::Build);
        a.book.start(9, 13);
        a.sent(9);
        finish(&a.book, 9, 13, Err("no memory".into()));
        assert!(a.book.failed_unasked(9, 13));
        a.build_failed(9);
        assert_eq!((a.standing(9, [6; 16]), a.standing(10, [6; 16])), ("failed", "waiting"));
        let built = a.skipped_built;
        a.todo.retain(|(t, _)| *t != 10);
        assert_eq!((turn(&mut a, 10, &m), a.skipped_built - built, a.skipped_failed), (Turn::Built, 0, 1));
        assert!(a.report().contains("; 1 more not built: their key's build failed"), "{}", a.report());
        // But not one whose object went before it was done.
        a.created(7, [9; 16], info());
        a.created(8, [9; 16], info());
        assert_eq!(turn(&mut a, 7, &m), Turn::Build);
        a.book.start(7, 12);
        a.sent(7);
        a.gone(7);
        assert_eq!(turn(&mut a, 8, &m), Turn::Build);
    }

    /// An object made again by the title before the renderer took its older request's result: a request
    /// already counted as let go or failed is not counted as gone too.
    #[test]
    fn a_request_is_counted_once() {
        for r in [Ok(pipe(5)), Err("no memory".to_string())] {
            for draw in [false, true] {
                let b = Book::default();
                b.start(1, 10);
                finish(&b, 1, 10, r.clone());
                if draw {
                    assert_eq!(b.ask(1, 11), Ask::NotAhead, "a draw's own request for the new object");
                } else {
                    b.start(1, 11);
                }
                let c = b.counts();
                assert_eq!((c.gone, c.released + c.failed), (0, 1));
                assert_eq!(c.started, c.released + c.kept + c.failed + c.gone + b.in_flight() as u64);
            }
        }
    }

    /// The title releases entries before their start: the line still reaches 100 %.
    #[test]
    fn released_before_the_start_leaves_the_total() {
        let mut a = queued(&[(1, 1), (2, 2)]);
        let first = a.todo.pop_front().unwrap();
        a.parked.push((first.0, None, 30));
        a.gone(1);
        a.gone(2);
        assert_eq!((a.listed, a.left()), (0, 0));
        assert!(a.report().starts_with("build ahead 0 / 0 (100 %)"), "{}", a.report());
    }

    /// An entry a draw or the warm-up got to first counts as done, not as left for ever.
    #[test]
    fn entries_made_elsewhere_count_as_done() {
        let mut a = queued(&[(1, 1), (2, 2), (3, 3), (4, 4)]);
        let m: Maps = ([(1, ())].into(), [(2, ())].into(), [(3, ())].into());
        for id in 1..=3 {
            assert_eq!(turn(&mut a, id, &m), Turn::Elsewhere);
        }
        assert_eq!(turn(&mut a, 4, &m), Turn::Build);
        a.give_up(4, GiveUp::Lost);
        assert!(a.keys.is_empty() && a.infos.is_empty());
        assert!(a.report().starts_with("build ahead 4 / 4 (100 %)"), "{}", a.report());
        assert!(a.report().contains("1 not startable") && a.report().contains("3 taken by draws or the warm-up"), "{}", a.report());
    }

    fn being() -> NotMade {
        NotMade::Being(Being::Translating)
    }

    /// Translating entries are kept for any length of time while jobs end now and then, however
    /// late and irregular the retries.
    #[test]
    fn waiting_while_translations_progress_is_not_given_up() {
        let mut a = queued(&[(1, 1)]);
        let (t0, nearly) = (Instant::now(), WAIT_LIMIT - Duration::from_secs(1));
        let (mut since, mut now, mut ended) = (None, t0, 0);
        for step in 0..100u64 {
            ended += 1;
            a.jobs_ended(ended, now);
            // The next retry comes almost a whole limit after that end.
            now += if step % 2 == 0 { nearly } else { Duration::from_millis(40) };
            let p = a.not_made(1, since, now, step, being()).expect("parked");
            assert_eq!((p.1, p.2), (Some(since.unwrap_or(now)), step + PARK_FRAMES));
            since = p.1;
        }
        assert!(now - t0 > 20 * WAIT_LIMIT);
        assert_eq!(a.skipped, 0);
    }

    /// With no job ending an entry is kept until the limit and given up at it, retried twice or
    /// two thousand times.
    #[test]
    fn given_up_at_the_limit_however_often_tried() {
        for tries in [1u32, 2000] {
            let mut a = queued(&[(1, 1)]);
            let t0 = Instant::now();
            let since = a.not_made(1, None, t0, 0, being()).expect("parked").1;
            let last = WAIT_LIMIT - Duration::from_secs(1);
            for n in 1..=tries {
                assert!(a.not_made(1, since, t0 + last * n / tries, 0, NotMade::Being(Being::RectStage)).is_some());
            }
            assert_eq!(a.not_made(1, since, t0 + WAIT_LIMIT, 0, being()), None);
            assert_eq!((a.skipped, a.why.waited), (1, 1));
        }
    }

    /// A quiet spell from before an entry began to wait does not count against it.
    #[test]
    fn an_older_quiet_spell_does_not_count() {
        let mut a = queued(&[(1, 1)]);
        let t0 = Instant::now();
        a.jobs_ended(1, t0);
        let later = t0 + Duration::from_secs(600);
        a.jobs_ended(1, later);
        let since = a.not_made(1, None, later, 0, being()).expect("kept at its first try").1;
        assert!(a.not_made(1, since, later + WAIT_LIMIT - Duration::from_secs(1), 0, being()).is_some());
        assert_eq!(a.not_made(1, since, later + WAIT_LIMIT, 0, being()), None);
    }

    /// A stuck or failed translation ends the entry at once, progress or not, and says why.
    #[test]
    fn a_give_up_says_why() {
        let mut a = queued(&[(1, 1), (2, 2), (3, 3)]);
        let now = Instant::now();
        a.jobs_ended(1, now);
        assert_eq!(a.not_made(1, None, now, 0, NotMade::Being(Being::Stuck)), None);
        assert_eq!(a.not_made(2, None, now, 0, NotMade::Failed("no such stage".into())), None);
        assert_eq!(a.not_made(3, None, now, 0, NotMade::Failed("later".into())), None);
        let r = a.report();
        assert!(r.contains("3 not startable"), "{r}");
        assert!(r.contains("0 waited 90 s with no translation job ending, 1 stuck translation, 2 failed, 0 lost (first: no such stage)"), "{r}");
    }
}

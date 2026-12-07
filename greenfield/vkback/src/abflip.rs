//! In-run A/B flip (`VKB_AB`): runtime switches (switches.rs) set by a timed schedule, so one run
//! measures both arms in the same scene, the same streaming state and the same machine state.
//!
//! Ported from ReVIctory (`crates/victory-gpu/src/ab.rs`, ReTerryDavis/ReVIctory 1e86438 by zeex64, from
//! Dxhiio/VIctory-Belobug-AMD 336f613; GPL-3.0-or-later, CREDITS.md; idea and method: a schedule of phases changed at a present, the arm of each frame logged, the first
//! frames after a change left out by the reader). Our own code: the schedule drives vkback's existing
//! runtime-switch registry (`umem::switches`, the same one `<VKB_LIVE_SHOT>.toggle` sets), marks each
//! change in the latency trace (`VKB_LAT`, event `abarm`) for `inrun_ab.py`, and refuses any switch that
//! is not registered as safe to change mid-run.
//!
//! `VKB_AB=<seconds>,<NAME>[=<a>/<b>][,<NAME>[=<a>/<b>]..]` (debug, off when unset):
//! - every `<seconds>` (2 or more; 8 is the suggested length), at a present, the next phase begins;
//! - one switch: phases go A B B A A B B A ..., so a slow drift over the run weighs both arms alike (the
//!   A/B/B/A rule of GOALS.md, inside one run). Two to four switches: phase n has switch k at its B value
//!   when bit k of (n mod 2^count) is set, so every combination comes in turn (ReVIctory's order);
//! - a flag switch's A value is 0 and its B value 1 unless `=<a>/<b>` names them (`UMEM_BIND_MERGE=1/0`);
//!   a number switch must name both (`VKB_REC_THREADS=3/1`);
//! - only the switches in `switches::all()` (the `runtime` column of toggles.txt) may be named: each was
//!   checked to give a correct result when its value changes between two reads (umem switches.rs, step 1).
//!   Any other name, a bad value or a bad length refuses the whole schedule (one log line; nothing flips),
//!   so a run never measures half an A/B by mistake.
//!
//! What it writes: at the start and at each change, one log line
//! `vkback live: ab phase <n> arm <A|B|bits> present <p> shown <s> t=<unix s> NAME=V (was W) ..`, and with
//! `VKB_LAT` one trace event `abarm <bits> <phase>` between the `present` events of the frames before and
//! after the change. The change is made after the present step (the shown frame was made under the old
//! arm), so the frame from present p to p+1 is the first frame of the new arm. Screenshots taken while it
//! runs carry their arm in their log line (present/shot.rs), for the pop score (`inrun_ab.py --bursts`).
//!
//! A `.toggle` file that sets a scheduled switch holds until the next phase, which sets it again.
//!
//! Owner: the speed gates (orchestra `inrun_ab.py`). Reason: an A/B/B/A of four runs of about an hour
//! has run-to-run noise that often leaves a result between 1x and 2x the spread (a second round); flips
//! every few seconds share the scene and the machine's state. Removal: when the speed gates no longer use
//! it (not before the plain A/B/B/A runner is retired).
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use umem::switches::{Kind, Switch};

/// Most switches in one schedule (2^4 = 16 phases per round).
const MAX_SWITCHES: usize = 4;
/// Shortest phase: under 2 s the frames left out after each change would be most of it.
const MIN_SECONDS: f64 = 2.0;
/// `BITS` when no schedule runs.
const OFF: u32 = u32::MAX;

/// The arm in force now (`OFF` without a schedule): the B bits of the switches.
static BITS: AtomicU32 = AtomicU32::new(OFF);
/// The phase in force now (with `BITS`, for the screenshot lines).
static PHASE: AtomicU64 = AtomicU64::new(0);

/// One switch of the schedule: its A and B values as text (applied through `apply_line`).
#[derive(Debug, Clone, PartialEq)]
struct Step {
    name: &'static str,
    a: String,
    b: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Plan {
    seconds: f64,
    steps: Vec<Step>,
}

impl Plan {
    /// The B bits of phase `n`.
    fn bits(&self, n: u64) -> u32 {
        if self.steps.len() == 1 {
            [0, 1, 1, 0][(n % 4) as usize]
        } else {
            (n % (1 << self.steps.len())) as u32
        }
    }
}

/// Reads the schedule's text against the runtime switches `all`; Err: why it is refused.
fn parse(text: &str, all: &[&[&'static Switch]]) -> Result<Plan, String> {
    let mut parts = text.split(',').map(str::trim);
    let secs = parts.next().unwrap_or("");
    let seconds: f64 = secs.parse().map_err(|_| format!("{secs:?} is not a number of seconds"))?;
    if !(seconds >= MIN_SECONDS && seconds.is_finite()) {
        return Err(format!("{seconds} s a phase: at least {MIN_SECONDS} s"));
    }
    let mut steps = Vec::new();
    for part in parts.filter(|p| !p.is_empty()) {
        let (name, values) = match part.split_once('=') {
            Some((n, v)) => (n.trim(), Some(v.trim())),
            None => (part, None),
        };
        let s = all
            .iter()
            .flat_map(|a| a.iter())
            .find(|s| s.name == name)
            .ok_or_else(|| format!("{name}: not a runtime switch, so not safe to change mid-run (toggles.txt runtime column)"))?;
        if steps.iter().any(|st: &Step| st.name == s.name) {
            return Err(format!("{name}: named twice"));
        }
        let (a, b) = match (values, s.kind) {
            (None, Kind::Flag) => ("0".to_string(), "1".to_string()),
            (None, Kind::Num) => return Err(format!("{name}: a number switch needs both values ({name}=<a>/<b>)")),
            (Some(v), _) => {
                let (a, b) = v.split_once('/').ok_or_else(|| format!("{name}={v}: give both values as <a>/<b>"))?;
                (a.trim().to_string(), b.trim().to_string())
            }
        };
        for v in [&a, &b] {
            if s.parse(v).is_none() {
                return Err(format!("{name}={v}: not a value of this switch"));
            }
        }
        if s.parse(&a) == s.parse(&b) {
            return Err(format!("{name}: A and B are the same value ({a})"));
        }
        steps.push(Step { name: s.name, a, b });
    }
    if steps.is_empty() {
        return Err("no switch named".into());
    }
    if steps.len() > MAX_SWITCHES {
        return Err(format!("{} switches: at most {MAX_SWITCHES}", steps.len()));
    }
    Ok(Plan { seconds, steps })
}

/// The arm's name for the log: `A`/`B` with one switch, the bits with more.
fn arm_name(plan: &Plan, bits: u32) -> String {
    match (plan.steps.len(), bits) {
        (1, 0) => "A".into(),
        (1, _) => "B".into(),
        _ => format!("{bits:0w$b}", w = plan.steps.len()),
    }
}

/// The schedule's state on the renderer thread.
struct Run {
    plan: Plan,
    started: std::time::Instant,
    phase: u64,
}

/// None: not read yet; Some(None): off or refused.
static RUN: Mutex<Option<Option<Run>>> = Mutex::new(None);

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Sets the switches of `bits` and returns the log line of the phase.
fn enter(plan: &Plan, phase: u64, bits: u32, present: u64, shown: u64) -> String {
    let all = crate::switches::all();
    let mut line = format!("vkback live: ab phase {phase} arm {} present {present} shown {shown} t={:.3}", arm_name(plan, bits), unix_now());
    for (k, st) in plan.steps.iter().enumerate() {
        let v = if bits >> k & 1 != 0 { &st.b } else { &st.a };
        match umem::switches::apply_line(&all, &format!("{}={v}", st.name)) {
            Ok((name, old, new)) => line += &format!(" {name}={new} (was {old})"),
            // Checked at the start; kept for a registry that changed under us.
            Err(e) => line += &format!(" refused: {e}"),
        }
    }
    PHASE.store(phase, Relaxed);
    BITS.store(bits, Relaxed);
    crate::lat::ev("abarm", u64::from(bits), phase);
    line
}

/// After each present step (live.rs `Call::Present`): starts the schedule at the first present and
/// moves to the next phase when its time came. One mutex and a clock read a present without `VKB_AB`
/// after the first: nothing else.
pub fn at_present(present: u64, shown: u64, log: &mut dyn FnMut(&str)) {
    let mut g = RUN.lock().unwrap_or_else(|p| p.into_inner());
    let run = g.get_or_insert_with(|| {
        let text = crate::envc!("VKB_AB").ok()?;
        match parse(text, &crate::switches::all()) {
            Ok(plan) => {
                let order = if plan.steps.len() == 1 { "A B B A" } else { "every combination in turn" };
                let names: Vec<String> = plan.steps.iter().map(|s| format!("{} A={} B={}", s.name, s.a, s.b)).collect();
                log(&format!("vkback live: ab flip on: a phase every {} s, {order}: {}", plan.seconds, names.join(", ")));
                let line = enter(&plan, 0, plan.bits(0), present, shown);
                log(&line);
                Some(Run { plan, started: std::time::Instant::now(), phase: 0 })
            }
            Err(e) => {
                log(&format!("vkback live: VKB_AB refused, nothing flips this run: {e}"));
                None
            }
        }
    });
    let Some(run) = run else { return };
    let phase = (run.started.elapsed().as_secs_f64() / run.plan.seconds) as u64;
    if phase != run.phase {
        run.phase = phase;
        let bits = run.plan.bits(phase);
        let line = enter(&run.plan, phase, bits, present, shown);
        log(&line);
    }
}

/// Whether `VKB_AB` names `switch`: for code that must be ready for both values from the start (a switch
/// whose B arm needs resources made at the start: it makes them whenever the schedule may turn it on).
/// Read from the text alone, so it answers before the first present; a refused schedule may still say yes.
pub fn names(switch: &str) -> bool {
    crate::envc!("VKB_AB").is_ok_and(|t| names_in(t, switch))
}

fn names_in(text: &str, switch: &str) -> bool {
    text.split(',').skip(1).any(|p| p.split('=').next().is_some_and(|n| n.trim() == switch))
}

/// The arm in force now as ` [ab bits <b> phase <n>]` for a log line (B bits of the switches; one switch:
/// 0 = A, 1 = B), empty without a schedule. The renderer thread sets both, and reads them for its shots.
pub fn tag() -> String {
    match BITS.load(Relaxed) {
        OFF => String::new(),
        b => format!(" [ab bits {b} phase {}]", PHASE.load(Relaxed)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static F: Switch = Switch::new("ABFLIP_TEST_FLAG", Kind::Flag, 1);
    static N: Switch = Switch::new("ABFLIP_TEST_NUM", Kind::Num, 3);
    static G: Switch = Switch::new("ABFLIP_TEST_FLAG2", Kind::Flag, 0);
    static H: Switch = Switch::new("ABFLIP_TEST_FLAG3", Kind::Flag, 0);
    static I: Switch = Switch::new("ABFLIP_TEST_FLAG4", Kind::Flag, 0);

    fn all() -> [&'static [&'static Switch]; 1] {
        static L: [&Switch; 5] = [&F, &N, &G, &H, &I];
        [&L]
    }

    #[test]
    fn schedules_are_read_and_bad_ones_refused() {
        let p = parse("8, ABFLIP_TEST_FLAG", &all()).unwrap();
        assert_eq!(p.seconds, 8.0);
        assert_eq!(p.steps, vec![Step { name: "ABFLIP_TEST_FLAG", a: "0".into(), b: "1".into() }]);
        let p = parse("10,ABFLIP_TEST_FLAG=1/0,ABFLIP_TEST_NUM=3/1", &all()).unwrap();
        assert_eq!((p.steps[0].a.as_str(), p.steps[0].b.as_str()), ("1", "0"));
        assert_eq!((p.steps[1].a.as_str(), p.steps[1].b.as_str()), ("3", "1"));
        for (bad, why) in [
            ("8", "no switch"),
            ("x,ABFLIP_TEST_FLAG", "not a number"),
            ("1.5,ABFLIP_TEST_FLAG", "at least"),
            ("inf,ABFLIP_TEST_FLAG", "at least"),
            ("8,VKB_NOT_RUNTIME", "not safe to change mid-run"),
            ("8,ABFLIP_TEST_NUM", "needs both values"),
            ("8,ABFLIP_TEST_NUM=3", "both values"),
            ("8,ABFLIP_TEST_NUM=3/x", "not a value"),
            ("8,ABFLIP_TEST_NUM=3/3", "the same value"),
            ("8,ABFLIP_TEST_FLAG,ABFLIP_TEST_FLAG", "named twice"),
            ("8,ABFLIP_TEST_FLAG,ABFLIP_TEST_NUM=1/2,ABFLIP_TEST_FLAG2,ABFLIP_TEST_FLAG3,ABFLIP_TEST_FLAG4", "at most 4"),
        ] {
            let e = parse(bad, &all()).unwrap_err();
            assert!(e.contains(why), "{bad:?}: {e}");
        }
    }

    #[test]
    fn a_schedule_names_its_switches() {
        assert!(names_in("8, VKB_X=1/0 ,VKB_Y", "VKB_X"));
        assert!(names_in("8,VKB_X,VKB_Y", "VKB_Y"));
        assert!(!names_in("8,VKB_XY", "VKB_X"));
        assert!(!names_in("VKB_X", "VKB_X"), "the first part is the length");
    }

    #[test]
    fn one_switch_goes_abba_and_more_go_through_every_combination() {
        let one = parse("8,ABFLIP_TEST_FLAG", &all()).unwrap();
        let seq: Vec<u32> = (0..8).map(|n| one.bits(n)).collect();
        assert_eq!(seq, [0, 1, 1, 0, 0, 1, 1, 0]);
        assert_eq!((arm_name(&one, 0), arm_name(&one, 1)), ("A".to_string(), "B".to_string()));
        let two = parse("8,ABFLIP_TEST_FLAG,ABFLIP_TEST_FLAG2", &all()).unwrap();
        let seq: Vec<u32> = (0..5).map(|n| two.bits(n)).collect();
        assert_eq!(seq, [0, 1, 2, 3, 0]);
        assert_eq!(arm_name(&two, 2), "10");
    }

    #[test]
    fn a_phase_sets_its_values_and_logs_them() {
        // `enter` applies through vkback's registry; a test switch of its own is not in it, so use the
        // registry's flag directly and check the line and the bits.
        let p = Plan { seconds: 8.0, steps: vec![Step { name: "UMEM_BIND_MERGE", a: "1".into(), b: "0".into() }] };
        let line = enter(&p, 1, 1, 40, 38);
        assert!(line.starts_with("vkback live: ab phase 1 arm B present 40 shown 38 t="), "{line}");
        assert!(line.ends_with("UMEM_BIND_MERGE=0 (was 1)"), "{line}");
        assert_eq!(tag(), " [ab bits 1 phase 1]");
        let line = enter(&p, 2, 0, 41, 39);
        assert!(line.ends_with("UMEM_BIND_MERGE=1 (was 0)"), "{line}");
    }
}

//! Worker pool for copying heap records during descriptor sync.

use std::env::VarError;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use victory_core::env::parse_var;

// Owner: victory-gpu descriptor heap sync. An override makes worker-count comparisons
// reproducible. Remove it when heap mirroring no longer uses this worker pool.
const VIEW_THREADS_ENV: &str = "VICTORY_VIEW_THREADS";
// 16 is the earlier clamp's limit; nothing above it has been measured, so raise it only with a measurement.
const MAX_VIEW_THREADS: usize = 16;

fn parse_view_threads(raw: Result<String, VarError>) -> Result<usize, String> {
    parse_var(VIEW_THREADS_ENV, raw, crate::cores::scaled(6, 1), |value| {
        value
            .parse::<usize>()
            .ok()
            .filter(|count| (1..=MAX_VIEW_THREADS).contains(count))
            .ok_or_else(|| format!("expected an integer from 1 to {MAX_VIEW_THREADS}"))
    })
}

fn view_threads() -> Result<usize, String> {
    static THREADS: OnceLock<Result<usize, String>> = OnceLock::new();
    THREADS
        .get_or_init(|| parse_view_threads(std::env::var(VIEW_THREADS_ENV)))
        .clone()
}

/// Validate and cache the descriptor worker count before the title is loaded (AGENTS.md rule 2).
/// An injected lookup checks a value without changing the startup cache.
pub fn validate_view_threads(
    lookup: Option<&dyn Fn(&str) -> Result<String, VarError>>,
) -> Result<(), String> {
    match lookup {
        Some(lookup) => parse_view_threads(lookup(VIEW_THREADS_ENV)),
        None => view_threads(),
    }
    .map(|_| ())
}

/// Threads kept for a kind of work, and the work they are at.
struct Pool {
    state: Mutex<State>,
    more: Condvar,
    idle: Condvar,
    /// One batch at a time.
    turn: Mutex<()>,
    threads: usize,
}

struct State {
    /// What to do with each number below `count`.
    work: Option<Work>,
    next: usize,
    count: usize,
    /// Helpers inside a call.
    running: usize,
    panicked: bool,
}

#[derive(Clone, Copy)]
struct Work(*const (dyn Fn(usize) + Sync));

// SAFETY: the closure may be called from any thread (`Sync`), and
// `Pool::each` keeps it alive until no helper is inside a call.
unsafe impl Send for Work {}

impl Pool {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new(name: &'static str, threads: usize) -> &'static Pool {
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            state: Mutex::new(State { work: None, next: 0, count: 0, running: 0, panicked: false }),
            more: Condvar::new(),
            idle: Condvar::new(),
            turn: Mutex::new(()),
            threads,
        }));
        for i in 1..threads {
            // (A helper that is not there is only missed.)
            let _ = std::thread::Builder::new().name(format!("{name}-{i}")).spawn(move || {
                crate::cores::keep_many_on_fast_cores(name);
                pool.help()
            });
        }
        pool
    }

    fn help(&self) {
        let mut state = self.state();
        loop {
            let Some((work, i)) = take(&mut state) else {
                state = self.more.wait(state).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            state.running += 1;
            drop(state);
            let working = crate::timeline::span("a spread job");
            // SAFETY: counted in `running`, so `each` has not returned.
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { (*work.0)(i) }));
            working.end();
            state = self.state();
            state.running -= 1;
            state.panicked |= ran.is_err();
            if state.running == 0 {
                self.idle.notify_all();
            }
        }
    }

    /// Calls `f` with every number below `count`, on the pool's threads and
    /// this one, and returns when every call has.
    fn each(&self, count: usize, f: &(dyn Fn(usize) + Sync)) {
        if count < 2 || self.threads < 2 {
            (0..count).for_each(f);
            return;
        }
        let _spread = crate::timeline::span("spread over threads");
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the lifetime is left out only until this call returns, and
        // it does not before no helper is inside `f` and none can enter.
        let work = Work(unsafe { std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const (dyn Fn(usize) + Sync + 'static)>(f) });
        let mut state = self.state();
        (state.work, state.next, state.count, state.panicked) = (Some(work), 0, count, false);
        drop(state);
        if count > self.threads {
            self.more.notify_all();
        } else {
            (1..count).for_each(|_| self.more.notify_one());
        }
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            loop {
                let Some((_, i)) = take(&mut self.state()) else { break };
                f(i);
            }
        }));
        let mut state = self.state();
        // (After a panic here: nothing more is begun.)
        state.work = None;
        while state.running > 0 {
            state = self.idle.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        let panicked = state.panicked;
        drop(state);
        if let Err(panic) = ran {
            std::panic::resume_unwind(panic);
        }
        assert!(!panicked, "a spread job panicked");
    }
}

/// The next number of the batch, if there is one.
fn take(state: &mut State) -> Option<(Work, usize)> {
    let work = state.work?;
    if state.next >= state.count {
        return None;
    }
    state.next += 1;
    Some((work, state.next - 1))
}

/// Calls `f` with every number below `count` on this thread and the heap-record workers.
/// `VICTORY_VIEW_THREADS` sets the pool size including this thread.
pub(crate) fn each_view(count: usize, f: &(dyn Fn(usize) + Sync)) {
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL
        .get_or_init(|| {
            let threads = view_threads().unwrap_or_else(|err| panic!("{err}"));
            Pool::new("victory-records", threads)
        })
        .each(count, f);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_preserves_the_scaled_default() {
        assert_eq!(parse_view_threads(Err(VarError::NotPresent)), Ok(crate::cores::scaled(6, 1)));
    }

    #[test]
    fn accepts_the_explicit_range() {
        for count in 1..=16 {
            assert_eq!(parse_view_threads(Ok(format!("  {count}  "))), Ok(count));
        }
    }

    #[test]
    fn rejects_invalid_thread_counts() {
        for value in ["", "  ", "four", "0", "-1", "17", "64", "18446744073709551616"] {
            let err = parse_view_threads(Ok(value.into())).unwrap_err();
            assert!(err.contains(VIEW_THREADS_ENV), "{err}");
            assert!(err.contains(&format!("{value:?}")), "{err}");
            assert!(err.contains("from 1 to 16"), "{err}");
        }
    }

    #[test]
    fn rejects_non_unicode_values() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let value = OsString::from_wide(&[0xD800]);
        let err = parse_view_threads(Err(VarError::NotUnicode(value))).unwrap_err();
        assert!(err.contains(VIEW_THREADS_ENV), "{err}");
        assert!(err.contains("invalid UTF-8"), "{err}");
    }
}

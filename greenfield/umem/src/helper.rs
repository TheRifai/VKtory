//! Starting our helper threads (bind sender, renderer workers, writers, diagnostics).
//!
//! Every helper thread of umem and vkback has to start: a run without one is not the build we test,
//! so a thread that cannot be started ends the process at that point (`loud::stop`) instead of a
//! slower or silent second path (AGENTS.md rule 33). The one place a helper is spawned, so no site
//! can forget the check.

use std::thread::JoinHandle;

/// Starts the helper thread `name` running `f`; a failed start stops the process.
#[track_caller]
pub fn spawn<T: Send + 'static>(name: impl Into<String>, f: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    let name = name.into();
    match std::thread::Builder::new().name(name.clone()).spawn(f) {
        Ok(h) => h,
        Err(e) => crate::loud::stop("a helper thread did not start", || format!("{name}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_started_helper_runs_under_its_name() {
        let h = super::spawn("umem-helper-test", || std::thread::current().name().map(str::to_owned));
        assert_eq!(h.join().unwrap().as_deref(), Some("umem-helper-test"));
    }
}

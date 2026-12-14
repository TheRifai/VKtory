//! The one thread that logs what the fixes counted.

use std::time::Duration;

/// One fix's counts in words: totals since the start, `None` while there is nothing to say.
pub(super) type Counts = fn() -> Option<String>;

/// Logs each of `counts` every 10 seconds when it changed. No thread when there is none.
pub(super) fn every_ten_seconds(counts: Vec<Counts>) {
    if counts.is_empty() {
        return;
    }
    let body = move || {
        let mut last = vec![None; counts.len()];
        loop {
            std::thread::sleep(Duration::from_secs(10));
            for (count, last) in counts.iter().zip(&mut last) {
                changed(count(), last).inspect(|line| tracing::info!("title fixes: {line}"));
            }
        }
    };
    std::thread::Builder::new().name("title-fix-counts".into()).spawn(body).expect("title fixes: no thread to log the counts");
}

/// `now` if it says something new since `last`, which it then becomes.
fn changed(now: Option<String>, last: &mut Option<String>) -> Option<String> {
    if now.is_none() || now == *last {
        return None;
    }
    last.clone_from(&now);
    now
}

#[cfg(test)]
mod tests {
    use super::changed;

    #[test]
    fn a_line_is_logged_once_per_change() {
        let mut last = None;
        assert_eq!(changed(None, &mut last), None);
        assert_eq!(changed(Some("1".into()), &mut last).as_deref(), Some("1"));
        assert_eq!(changed(Some("1".into()), &mut last), None);
        assert_eq!(changed(Some("2".into()), &mut last).as_deref(), Some("2"));
    }
}

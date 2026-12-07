//! The panel's frame record: one entry per title present over the last minute.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const KEEP: Duration = Duration::from_secs(60);
/// Bars in the graph.
pub(super) const BARS: usize = 60;

#[derive(Default)]
pub(super) struct Frames {
    /// (when the present came, ms since the one before, whether the frame was shown)
    list: VecDeque<(Instant, f32, bool)>,
    last: Option<Instant>,
}

#[derive(Default, Debug, PartialEq)]
pub(super) struct Summary {
    /// Presents the title made and frames shown in the last second.
    pub made: u32,
    pub shown: u32,
    /// The frame times of the last `BARS` frames, oldest first, ms.
    pub graph: Vec<f32>,
    /// The frame time 99 % and 99.9 % of the last minute's frames did not exceed, and the longest, ms.
    pub low1: f32,
    pub low01: f32,
    pub worst: f32,
}

impl Frames {
    pub fn push(&mut self, now: Instant, shown: bool) {
        if let Some(last) = self.last {
            self.list.push_back((now, now.duration_since(last).as_secs_f32() * 1e3, shown));
        }
        self.last = Some(now);
        while self.list.front().is_some_and(|f| now.duration_since(f.0) > KEEP) {
            self.list.pop_front();
        }
    }

    pub fn summary(&self, now: Instant) -> Summary {
        let second = Duration::from_secs(1);
        let recent = self.list.iter().rev().take_while(|f| now.saturating_duration_since(f.0) <= second);
        let (mut made, mut shown) = (0, 0);
        for f in recent {
            made += 1;
            shown += u32::from(f.2);
        }
        let mut times: Vec<f32> = self.list.iter().map(|f| f.1).collect();
        times.sort_by(f32::total_cmp);
        let at = |q: f32| times.get(((times.len() as f32 * q) as usize).min(times.len().saturating_sub(1))).copied().unwrap_or(0.0);
        let skip = self.list.len().saturating_sub(BARS);
        Summary { made, shown, graph: self.list.iter().skip(skip).map(|f| f.1).collect(), low1: at(0.99), low01: at(0.999), worst: times.last().copied().unwrap_or(0.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_the_last_second_and_the_lows_of_the_minute() {
        let t0 = Instant::now();
        let mut f = Frames::default();
        // 100 frames, 10 ms apart, every fourth not shown; then one 200 ms frame.
        for i in 0..=100u64 {
            f.push(t0 + Duration::from_millis(10 * i), i % 4 != 0);
        }
        let end = t0 + Duration::from_millis(1200);
        f.push(end, true);
        let s = f.summary(end);
        assert_eq!(s.worst.round(), 200.0);
        // One slow frame in 101 is above the 99 % mark and at the 99.9 % mark.
        assert_eq!(s.low1.round(), 10.0);
        assert_eq!(s.low01.round(), 200.0);
        assert_eq!(s.graph.len(), BARS);
        // Frames from 200 ms on are within the last second of 1200 ms.
        assert_eq!(s.made, 82);
        assert!(s.shown < s.made);
    }

    #[test]
    fn old_frames_leave() {
        let t0 = Instant::now();
        let mut f = Frames::default();
        f.push(t0, true);
        f.push(t0 + Duration::from_millis(500), true);
        f.push(t0 + Duration::from_secs(120), true);
        assert_eq!(f.list.len(), 1);
    }
}

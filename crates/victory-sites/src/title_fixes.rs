//! Where the fixes for bugs in the title's own code act (the fixes and why: victory-loader
//! `title_fixes.rs`). Each fix is behind its own switch, off by default.

/// A `call rel32` in the title that the loader can send to one of its own functions, which then
/// calls `target` itself.
#[derive(Debug, Clone, Copy)]
pub struct Call {
    /// Our own words for what the call does there.
    pub what: &'static str,
    /// Where the call is, from the image base.
    pub rva: usize,
    /// The five bytes there.
    pub bytes: [u8; 5],
    /// The function it calls, from the image base.
    pub target: usize,
}

impl Call {
    /// Where `bytes` at `rva` go: `None` when they are no `call rel32` to an offset in the image.
    pub fn goes_to(&self) -> Option<usize> {
        let [0xe8, a, b, c, d] = self.bytes else { return None };
        (self.rva + 5).checked_add_signed(i32::from_le_bytes([a, b, c, d]) as isize)
    }
}

/// The tint lookup that never stops on a missing key (victory-loader `title_fixes/tint.rs`).
#[derive(Debug)]
pub struct TintLookup {
    /// "Next group, back to the loop's head", and its bytes.
    pub step: usize,
    pub step_bytes: [u8; 7],
    /// The loop's head.
    pub head: usize,
    /// The function's way out (the whole of it), and its bytes.
    pub exit: usize,
    pub exit_bytes: [u8; 17],
}

/// The weather schedule (victory-loader `title_fixes/weather.rs`).
#[derive(Debug)]
pub struct WeatherFix {
    /// The release of a forced weather: "add seconds" before its first and its second look.
    pub release_look: Call,
    pub release_second_look: Call,
    /// The look "in h hours".
    pub look_ahead: Call,
    /// The end of the last hold: "today at", then "how far is that from the clock".
    pub hold_date: Call,
    pub hold_compare: Call,
    /// "The day before" in a look.
    pub day_before: Call,
    /// "Clear the lasting weather" in the script command.
    pub clear_lasting: Call,
    /// Adds days (edx) to a date (rcx).
    pub add_days: usize,
    /// Sets a date (rcx) to a day, month and year (edx, r8d, r9d).
    pub set_date: usize,
    /// The world clock (32 bytes), the calendar's offsets (days, `i32`; part of a day, `f32`).
    pub clock: usize,
    pub day_offset: usize,
    pub time_offset: usize,
    /// The forced weather (`i32`, below 0 for none) and the flag of one that lasts.
    pub forced: usize,
    pub lasting: usize,
    /// Pointer to the calendar's rules.
    pub calendar_rules: usize,
}

impl WeatherFix {
    pub fn calls(&self) -> [&Call; 7] {
        [
            &self.release_look,
            &self.release_second_look,
            &self.look_ahead,
            &self.hold_date,
            &self.hold_compare,
            &self.day_before,
            &self.clear_lasting,
        ]
    }
}

/// The rain's height range (victory-loader `title_fixes/rain.rs`).
#[derive(Debug)]
pub struct RainRange {
    /// The copy of the view for the draws.
    pub copy_view: Call,
    /// The draws take that copy.
    pub draw_view: Call,
    /// The build asks for the rain object: for the range's low end, then for its high end.
    pub build_low: Call,
    pub build_high: Call,
    /// In the rain object: the copied view, and the range (two `f32`).
    pub view: usize,
    pub range: usize,
}

impl RainRange {
    pub fn calls(&self) -> [&Call; 4] {
        [&self.copy_view, &self.draw_view, &self.build_low, &self.build_high]
    }
}

/// One of the two functions that take a frame block.
#[derive(Debug)]
pub struct BlockTaker {
    /// The first try to take one.
    pub take: Call,
    /// The two waits for a share.
    pub share: [Call; 2],
    /// The wait for a free block: its begin, and the mark after each millisecond.
    pub wait_begins: Call,
    pub after_sleep: Call,
}

/// The blocks of view descriptors a frame is recorded with (victory-loader `title_fixes/frame_blocks.rs`).
#[derive(Debug)]
pub struct FrameBlocks {
    pub takers: [BlockTaker; 2],
    /// How many were made (`u32`).
    pub made: usize,
}

impl FrameBlocks {
    pub fn calls(&self) -> impl Iterator<Item = &Call> {
        self.takers.iter().flat_map(|t| [&t.take, &t.share[0], &t.share[1], &t.wait_begins, &t.after_sleep])
    }
}

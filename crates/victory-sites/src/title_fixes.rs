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




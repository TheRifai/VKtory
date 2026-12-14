//! `VICTORY_TINT_FIX`: the tint lookup that never stops on a missing key.
//!
//! **The bug.** The title keeps a table of tints in groups of 16 slots, one tag byte a slot, the
//! tag 0x80 for an empty one. A lookup goes from group to group until it finds its key. The three other
//! functions that walk that table also stop at a group with an empty slot: the key would have gone there,
//! so it is not in the table. This one does not, so a key that is missing keeps a render worker in the
//! loop for ever, and the frame waits for that worker: the game freezes.
//!
//! **The fix.** The step to the next group goes to a stub that asks the question the other lookups
//! ask, in the same way (`vpsignb` first, so only 0x80 counts). No empty slot: on to the next group
//! as before. One: the function returns, and that object goes without its tint for this frame.
//!
//! From ReVIctory 40a51110 (SovietBearz0r, GPL-3.0), after larp #553; the stub is our own.

use super::{block::Block, is_stock, put_in, report::Counts, word};
use crate::hooks::{call_rel, write_code};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use victory_sites::TintLookup;

/// Owner: the maintainer's yes of 2026-12-14 for this one fix in the title's code. Reason: a freeze
/// with a render worker spinning in the lookup. Removal: when the title's table never misses a key
/// with our layer (the count here stays 0 over long play).
fn wanted() -> &'static str {
    word("VICTORY_TINT_FIX", std::env::var("VICTORY_TINT_FIX").ok().as_deref(), &["0", "1"])
}

/// What the stub writes: how many lookups it ended, and the last key that was missing.
#[repr(C)]
struct Missing {
    count: AtomicU64,
    key: AtomicU32,
}
static MISSING: Missing = Missing { count: AtomicU64::new(0), key: AtomicU32::new(0) };

fn counts() -> Option<String> {
    let n = MISSING.count.load(Relaxed);
    (n > 0).then(|| format!("tint: {n} lookups of a missing key ended (last key {:#x})", MISSING.key.load(Relaxed)))
}

/// Puts in what the switch asks for and says so in the log: what to report, if anything.
///
/// # Safety
/// `base` is the mapped title executable that `sites` belong to; no title code is running.
pub(super) unsafe fn start(base: usize, sites: Option<&'static TintLookup>) -> Option<Counts> {
    let mode = wanted();
    // SAFETY: from the contract.
    let install = |sites| unsafe { install(base, sites) };
    put_in("tint lookup fix", "VICTORY_TINT_FIX", mode, sites, install).then_some(counts)
}

/// # Safety
/// `base` is the mapped image `sites` belong to; none of its code is running.
unsafe fn install(base: usize, sites: &TintLookup) -> Result<(), &'static str> {
    // SAFETY: from the contract.
    unsafe { is_stock(base, &[(sites.step, &sites.step_bytes), (sites.exit, &sites.exit_bytes)]) }?;
    let at = base + sites.step;
    let mut block = Block::near(at).ok_or("no memory near the title's code")?;
    let stub = block
        .put_with_unwind(&stub(base + sites.head, base + sites.exit), &UNWIND)
        .ok_or("the stub or its unwind information could not be placed")?;
    let [_, a, b, c, d] = call_rel(at, stub).ok_or("the stub is out of reach")?;
    // jmp stub; a two-byte nop for the rest of the instructions it replaces.
    // SAFETY: from the contract; the seven bytes are the ones checked above.
    if !unsafe { write_code(at, &[0xe9, a, b, c, d, 0x66, 0x90]) } {
        return Err("the title's code could not be written");
    }
    block.keep();
    Ok(())
}

/// What runs in place of "next group". From the loop: eax is the group just looked at (rax's upper half is 0), r10d the
/// last group, rdx the table, ecx the key. rbx, r11, xmm1 and the flags are free: the loop's head
/// sets them all before it reads them. (rbx is not the group's address on both ways here, so it is
/// worked out again.)
///
/// The two jumps out go through r11 on purpose: Windows takes a `jmp rel32` out of a function for
/// the end of it, and a stack walk from that instruction would go wrong. The jump into the stub is such
/// a one (seven bytes hold no other): a walk from exactly there, which only a sampler could start, as
/// that instruction cannot fault, misses the callers.
fn stub(head: usize, exit: usize) -> Vec<u8> {
    let mut c = vec![
        0x48, 0x8d, 0x1c, 0xc0, // lea rbx, [rax+rax*8]
        0x48, 0xc1, 0xe3, 0x04, // shl rbx, 4
        0xc5, 0xfa, 0x6f, 0x0c, 0x1a, // vmovdqu xmm1, [rdx+rbx]     the group's 16 tags
        0xc4, 0xe2, 0x71, 0x08, 0xc9, // vpsignb xmm1, xmm1, xmm1     only 0x80 keeps its top bit
        0xc5, 0x79, 0xd7, 0xd9, // vpmovmskb r11d, xmm1
        0x45, 0x85, 0xdb, // test r11d, r11d
        0x75, 0x0f, // jnz missing
        0xff, 0xc0, // inc eax
    ];
    let jump = |c: &mut Vec<u8>, to: usize| {
        c.extend([0x49, 0xbb]); // mov r11, imm64
        c.extend((to as u64).to_le_bytes());
        c.extend([0x41, 0xff, 0xe3]); // jmp r11
    };
    jump(&mut c, head);
    // missing: the function returns nothing, so rax is free.
    c.extend([0x48, 0xb8]); // mov rax, imm64
    c.extend((&raw const MISSING as u64).to_le_bytes());
    c.extend([0xf0, 0x48, 0xff, 0x00]); // lock inc qword [rax]
    c.extend([0x89, 0x48, std::mem::offset_of!(Missing, key) as u8]); // mov [rax+key], ecx
    jump(&mut c, exit);
    c
}

/// The stub runs in the lookup's own stack frame, so its `UNWIND_INFO` (version 1) is that frame,
/// complete from the first byte on: `sub rsp, 0x28` after eight pushes.
const UNWIND: [u8; 24] = [
    0x01, 0x00, 9, 0x00, // version 1, no prologue of its own, 9 codes, no frame register
    0x00, 0x42, // sub rsp, 0x28
    0x00, 0x30, // push rbx
    0x00, 0x50, // push rbp
    0x00, 0x70, // push rdi
    0x00, 0x60, // push rsi
    0x00, 0xc0, // push r12
    0x00, 0xd0, // push r13
    0x00, 0xe0, // push r14
    0x00, 0xf0, // push r15
    0x00, 0x00, // (an even number of codes)
];

#[cfg(test)]
#[path = "tint_tests.rs"]
mod tests;

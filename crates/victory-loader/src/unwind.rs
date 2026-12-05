//! Walks a thread's stack by each function's x64 unwind data, and reads
//! nothing outside that thread's stack.
//!
//! The walk interprets the unwind data itself instead of calling
//! `RtlVirtualUnwind`. The system's unwinder reads saved registers wherever
//! the frame register points, and reads nothing it checks first. For a thread
//! suspended at any instruction (`VICTORY_STACKS`, `VICTORY_PROFILE`), or for
//! a frame reached through the guessed return address of code without unwind
//! data, the frame register need not point into the stack, and the unwinder
//! faults inside the sampling thread (another fork's profiler read 0x0 and 0x8
//! under Wine). Here every stack read is checked against the thread's stack
//! first; a read outside it ends the walk with a [`Stop`], which the caller
//! prints once per kind ([`note`]) and counts ([`stops`]).
//!
//! The rules are the x64 ABI's unwind codes as Wine's `RtlVirtualUnwind2`
//! (x86_64 part of `dlls/ntdll/unwind.c`, with `is_inside_epilog`,
//! `interpret_epilog` and `get_opcode_size`; read at wine-mirror 42c95e6)
//! applies them, so this walk and the unwinder that runs the title's own
//! exception handling agree on every frame:
//! - `frame` is the frame register less 16 x the frame offset whenever the
//!   unwind info names a frame register, otherwise `rsp` as the step began;
//!   `UWOP_SET_FPREG` sets `rsp` to it and the `SAVE_*` codes read from it.
//!   One frame base serves the whole chain: a chained info's codes are the
//!   fragment's own codes continued, so the base is not reset to the `rsp`
//!   the fragment's codes leave (Wine sets it once before its loop, and
//!   Windows passes it unchanged down the chain);
//! - inside the prolog (`pc` below `begin + prolog`), only the codes whose
//!   offset is at most `pc - begin` apply;
//! - outside it, the primary entry (not a chained one) is first checked for
//!   an epilogue, which is then interpreted instead, when it has at least one
//!   code or chains to another info (Wine checks again at each chain level,
//!   which reaches a code-less fragment's epilogue through its parent);
//! - `UWOP_PUSH_MACHFRAME` applies only as the last code of an info that
//!   chains nothing (Wine skips it otherwise, with a FIXME);
//! - chained info restarts with the chained entry; without a machine frame,
//!   the return address is popped last.
//!
//! One deviation follows Windows instead of Wine: inside the prolog of an
//! info that chains nothing, the frame register is used only once that
//! info's `UWOP_SET_FPREG` is in effect at `pc`; before it, the frame base
//! is `rsp` (Wine uses the register, whose value there is still the
//! caller's).
//!
//! Other deviations, each one only read less than Wine reads: XMM saves are not read
//! (the walk reports integer registers only), and code bytes are read only
//! inside the function's own `[begin, end)` (Wine reads the epilogue's bytes
//! unchecked); a jump in a would-be epilogue that cannot be decoded within
//! the function means "no epilogue". Codes the ABI does not define (7, and
//! 11-15) stop the walk instead of being skipped with a FIXME, since what
//! they would read is unknown. The unwind info itself is read unchecked: it
//! sits in the image the system's function table pointed at (a loaded module,
//! or a table a JIT registered with `RtlAddFunctionTable`), which the system
//! unwinder trusts the same way.

use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, IMAGE_RUNTIME_FUNCTION_ENTRY, RtlLookupFunctionEntry,
};

/// Frames listed per walk.
pub(crate) const MAX_FRAMES: usize = 40;

/// Chained unwind infos followed per frame. Compilers chain one or two deep;
/// more is a chain that loops.
const MAX_CHAIN: usize = 32;

/// Instructions decoded in a would-be epilogue: an `add` or `lea`, at most
/// the 16 integer registers popped, and the `ret` or jump.
const MAX_EPILOGUE: usize = 20;

/// The index of `rsp` among the integer registers.
const RSP: usize = 4;

/// `UNW_FLAG_CHAININFO`.
const CHAININFO: u8 = 4;

/// A `CONTEXT` at the 16-byte alignment `GetThreadContext` and
/// `RtlCaptureContext` need; windows-sys declares `CONTEXT` without it, and a
/// copy on the stack can land 8 bytes off and fault (seen in a debug build).
#[repr(C, align(16))]
pub(crate) struct Aligned16(pub(crate) CONTEXT);

/// The integer registers in the unwind codes' numbering (rax, rcx, rdx, rbx,
/// rsp, rbp, rsi, rdi, r8-r15), and `rip`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Regs {
    pub(crate) gpr: [u64; 16],
    pub(crate) rip: u64,
}

impl Regs {
    fn of(c: &CONTEXT) -> Self {
        Self {
            gpr: [
                c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11,
                c.R12, c.R13, c.R14, c.R15,
            ],
            rip: c.Rip,
        }
    }

    /// rbx, rbp, rsi, rdi, r12-r15: what each frame restores.
    fn nonvolatile(&self) -> [u64; 8] {
        let g = &self.gpr;
        [g[3], g[5], g[6], g[7], g[12], g[13], g[14], g[15]]
    }
}

/// Why a walk ended before the thread's start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stop {
    /// The frame being unwound: its instruction and stack pointer.
    pub(crate) rip: u64,
    pub(crate) rsp: u64,
    pub(crate) why: Why,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// A read the frame's unwind needs lies outside the thread's stack (from
    /// the stack pointer the walk began at up to the stack's base).
    Outside { what: Read, at: u64 },
    /// Unwind info of a version, or with a code, the x64 ABI does not define.
    UnknownUnwindInfo { version: u8, code: u8 },
    /// Chained unwind info deeper than [`MAX_CHAIN`]: a loop.
    ChainTooDeep,
}

/// What a stack read was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Read {
    ReturnAddress,
    PushedRegister,
    SavedRegister,
    MachineFrame,
    EpiloguePop,
}

impl Why {
    fn kind(&self) -> usize {
        match self {
            Why::Outside { .. } => 0,
            Why::UnknownUnwindInfo { .. } => 1,
            Why::ChainTooDeep => 2,
        }
    }
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (rip, rsp) = (self.rip, self.rsp);
        match self.why {
            Why::Outside { what, at } => write!(
                f,
                "the {what:?} read at {at:#x} is outside the thread's stack (frame rip {rip:#x} \
                 rsp {rsp:#x})"
            ),
            Why::UnknownUnwindInfo { version, code } => write!(
                f,
                "unwind info version {version} code {code} is not in the x64 ABI (frame rip \
                 {rip:#x} rsp {rsp:#x})"
            ),
            Why::ChainTooDeep => write!(
                f,
                "chained unwind info loops (frame rip {rip:#x} rsp {rsp:#x})"
            ),
        }
    }
}

/// Walks that stopped early, per [`Why`] kind.
static STOPS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// Counts a stopped walk and prints the first of each kind in full. Called
/// once the walked thread runs again: printing takes the stderr lock, which a
/// suspended thread may hold.
pub(crate) fn note(stop: &Stop) {
    if STOPS[stop.why.kind()].fetch_add(1, Ordering::Relaxed) == 0 {
        eprintln!(
            "VIctory: a stack walk stopped early: {stop}; later ones of this kind are only counted \
             (the stack dump's and the profile's last line)"
        );
    }
}

/// The stopped walks so far, for a summary line: `None` when there were none.
pub(crate) fn stops() -> Option<String> {
    let [outside, unknown, chain] = STOPS.each_ref().map(|s| s.load(Ordering::Relaxed));
    (outside + unknown + chain > 0).then(|| {
        format!(
            "stack walks stopped early: {outside} at a read outside the stack, {unknown} at unknown \
             unwind info, {chain} at a chain loop"
        )
    })
}

/// The part of the thread's stack a walk may read: `[low, high)`.
#[derive(Clone, Copy)]
struct Stack {
    low: u64,
    high: u64,
}

impl Stack {
    fn read(&self, at: u64, what: Read, regs: &Regs) -> Result<u64, Stop> {
        let inside = at >= self.low && at.checked_add(8).is_some_and(|end| end <= self.high);
        if !inside {
            return Err(Stop {
                rip: regs.rip,
                rsp: regs.gpr[RSP],
                why: Why::Outside { what, at },
            });
        }
        // SAFETY: `[at, at + 8)` lies between the walked thread's stack pointer
        // and its stack's base, which that thread has used and so committed;
        // the thread is suspended or is this one.
        Ok(unsafe { (at as *const u64).read_unaligned() })
    }
}

/// A function table entry: relative to its image.
#[derive(Clone, Copy, Debug)]
struct Function {
    begin: u32,
    end: u32,
    unwind: u32,
}

impl Function {
    fn of(entry: &IMAGE_RUNTIME_FUNCTION_ENTRY) -> Self {
        Self {
            begin: entry.BeginAddress,
            end: entry.EndAddress,
            // SAFETY: both fields of the union are the same u32.
            unwind: unsafe { entry.Anonymous.UnwindData },
        }
    }
}

/// Reads of the unwind info, which the system's function table pointed at.
fn info_u8(at: u64) -> u8 {
    // SAFETY: inside the unwind info of a function table the system returned;
    // see the module comment.
    unsafe { (at as *const u8).read() }
}

fn info_u16(at: u64) -> u16 {
    u16::from_le_bytes([info_u8(at), info_u8(at + 1)])
}

fn info_u32(at: u64) -> u32 {
    u32::from_le_bytes([
        info_u8(at),
        info_u8(at + 1),
        info_u8(at + 2),
        info_u8(at + 3),
    ])
}

/// The function's own code bytes, `[start, end)`: the only code a step reads.
struct Code {
    start: u64,
    end: u64,
}

impl Code {
    fn byte(&self, at: u64) -> Option<u8> {
        // SAFETY: inside the function the system's table names, whose code the
        // thread was running or called from, so mapped.
        (at >= self.start && at < self.end).then(|| unsafe { (at as *const u8).read() })
    }

    fn i8(&self, at: u64) -> Option<i64> {
        Some(i64::from(self.byte(at)? as i8))
    }

    fn i32(&self, at: u64) -> Option<i64> {
        let b = [
            self.byte(at)?,
            self.byte(at + 1)?,
            self.byte(at + 2)?,
            self.byte(at + 3)?,
        ];
        Some(i64::from(i32::from_le_bytes(b)))
    }

    fn u16(&self, at: u64) -> Option<u16> {
        Some(u16::from_le_bytes([self.byte(at)?, self.byte(at + 1)?]))
    }
}

/// One instruction of an epilogue, as `interpret_epilog` applies it.
#[derive(Clone, Copy, Debug)]
enum EpilogueOp {
    /// `add $n, %rsp`.
    Add(i64),
    /// `lea n(reg), %rsp`.
    Lea { base: usize, disp: i64 },
    /// `pop reg`.
    Pop(usize),
    /// `ret $n` (0 for `ret`, `rep ret` and a jump out of the function).
    Ret(u16),
}

/// Where a function table entry's function starts, after its chain: an
/// entry for a part of a function names the main function's entry.
fn main_start(image: u64, mut f: Function) -> u64 {
    for _ in 0..MAX_CHAIN {
        let info = image + u64::from(f.unwind);
        if f.unwind == 0 || (info_u8(info) >> 3) & CHAININFO == 0 {
            break;
        }
        let chain = info + 4 + ((u64::from(info_u8(info + 2)) + 1) & !1) * 2;
        f = Function {
            begin: info_u32(chain),
            end: info_u32(chain + 4),
            unwind: info_u32(chain + 8),
        };
    }
    image + u64::from(f.begin)
}

/// The function table entry covering `pc`, with its image's base.
type Lookup<'a> = &'a dyn Fn(u64) -> Option<(u64, Function)>;

/// The epilogue `pc` is in, decoded as Wine's `is_inside_epilog` accepts it:
/// an optional `add` to or `lea` into `rsp` with a REX.W prefix, pops, then
/// `ret`, `rep ret` or a jump out of the function. `None` when `pc` is not in
/// one, or its bytes leave the function.
fn epilogue(
    code: &Code,
    image: u64,
    function: Function,
    lookup: Lookup,
    mut pc: u64,
) -> Option<([EpilogueOp; MAX_EPILOGUE], usize)> {
    let mut ops = [EpilogueOp::Ret(0); MAX_EPILOGUE];
    let mut n = 0;
    let b0 = code.byte(pc)?;
    if b0 & 0xf8 == 0x48 {
        match code.byte(pc + 1)? {
            0x81 if b0 == 0x48 && code.byte(pc + 2)? == 0xc4 => {
                ops[0] = EpilogueOp::Add(code.i32(pc + 3)?);
                (n, pc) = (1, pc + 7);
            }
            0x83 if b0 == 0x48 && code.byte(pc + 2)? == 0xc4 => {
                ops[0] = EpilogueOp::Add(code.i8(pc + 3)?);
                (n, pc) = (1, pc + 4);
            }
            0x81 | 0x83 => return None,
            0x8d => {
                let modrm = code.byte(pc + 2)?;
                // REX.R and REX.X clear, destination rsp, no SIB byte.
                if b0 & 0x06 != 0 || (modrm >> 3) & 7 != 4 || modrm & 7 == 4 {
                    return None;
                }
                let base = usize::from(modrm & 7) + usize::from(b0 & 1) * 8;
                let (disp, len) = match modrm >> 6 {
                    1 => (code.i8(pc + 3)?, 4),
                    2 => (code.i32(pc + 3)?, 7),
                    _ => return None,
                };
                ops[0] = EpilogueOp::Lea { base, disp };
                (n, pc) = (1, pc + len);
            }
            _ => {}
        }
    }
    let inside = |target: u64| {
        let (start, end) = (
            image + u64::from(function.begin),
            image + u64::from(function.end),
        );
        (start..end).contains(&target)
            || lookup(target).is_some_and(|(i, f)| main_start(i, f) == main_start(image, function))
    };
    while n < MAX_EPILOGUE {
        let mut rex = 0;
        let mut b = code.byte(pc)?;
        if b & 0xf0 == 0x40 {
            rex = b & 0x0f;
            pc += 1;
            b = code.byte(pc)?;
        }
        let ret = match b {
            0x58..=0x5f => {
                ops[n] = EpilogueOp::Pop(usize::from(b - 0x58) + usize::from(rex & 1) * 8);
                n += 1;
                pc += 1;
                continue;
            }
            0xc2 => EpilogueOp::Ret(code.u16(pc + 1)?),
            0xc3 => EpilogueOp::Ret(0),
            0xe9 if !inside(pc.wrapping_add(5).wrapping_add_signed(code.i32(pc + 1)?)) => {
                EpilogueOp::Ret(0)
            }
            0xeb if !inside(pc.wrapping_add(2).wrapping_add_signed(code.i8(pc + 1)?)) => {
                EpilogueOp::Ret(0)
            }
            0xf3 if code.byte(pc + 1)? == 0xc3 => EpilogueOp::Ret(0),
            0xff if rex == 0 || rex == 8 => {
                let modrm = code.byte(pc + 1)?;
                if modrm == 0x25 || (rex != 0 && (modrm >> 3) & 7 == 4) {
                    EpilogueOp::Ret(0)
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        ops[n] = ret;
        return Some((ops, n + 1));
    }
    None
}

/// The number of code slots an unwind code takes (`get_opcode_size`).
fn slots(code: u8, info: u8) -> usize {
    match code {
        1 => 2 + usize::from(info != 0),
        4 | 6 | 8 => 2,
        5 | 9 => 3,
        _ => 1,
    }
}

/// Whether the info's frame register holds its frame at `prolog_offset`
/// (`u64::MAX` outside the prolog). Inside the prolog of an info that chains
/// nothing, only once its `UWOP_SET_FPREG` has run: before, the register still
/// holds the caller's value, and Windows takes the frame base from `rsp`
/// (module comment). An info without that code, or one that chains, keeps
/// Wine's rule: the register whenever the info names one.
fn fpreg_in_effect(info: u64, count: usize, flags: u8, prolog_offset: u64) -> bool {
    if prolog_offset == u64::MAX || flags & CHAININFO != 0 {
        return true;
    }
    let mut i = 0;
    while i < count {
        let (offset, op) = (
            info_u8(info + 4 + 2 * i as u64),
            info_u8(info + 5 + 2 * i as u64),
        );
        if op & 0x0f == 3 {
            return prolog_offset >= u64::from(offset);
        }
        i += slots(op & 0x0f, op >> 4);
    }
    true
}

/// Unwinds one frame: `regs` become the caller's, at its return address.
/// `function` is the entry covering `regs.rip` in `image`, `None` for code
/// without unwind data, whose return address is taken to be at `rsp`.
fn step(
    regs: &mut Regs,
    image: u64,
    function: Option<Function>,
    stack: &Stack,
    lookup: Lookup,
) -> Result<(), Stop> {
    let at_start = *regs;
    let stop = |why| Stop {
        rip: at_start.rip,
        rsp: at_start.gpr[RSP],
        why,
    };
    let Some(primary) = function else {
        regs.rip = stack.read(regs.gpr[RSP], Read::ReturnAddress, &at_start)?;
        regs.gpr[RSP] += 8;
        return Ok(());
    };
    let pc = regs.rip;
    // The frame base for the whole chain (module comment): `rsp` at the paused
    // instruction unless an info's frame register is in effect. Not reset per
    // chained info; `frame_base_is_fixed_across_a_chain` locks this.
    let mut frame = regs.gpr[RSP];
    let mut f = primary;
    let mut machine_frame = false;
    let mut chained = false;
    let mut depth = 0;
    loop {
        depth += 1;
        if depth > MAX_CHAIN {
            return Err(stop(Why::ChainTooDeep));
        }
        // An entry without unwind info (`main_start` stops at it too): there is
        // nothing at `image + 0` to interpret.
        if f.unwind == 0 {
            return Err(stop(Why::UnknownUnwindInfo {
                version: 0,
                code: 0,
            }));
        }
        let info = image + u64::from(f.unwind);
        let head = info_u8(info);
        let (version, flags) = (head & 7, head >> 3);
        let (prolog, count) = (u64::from(info_u8(info + 1)), usize::from(info_u8(info + 2)));
        let frame_byte = info_u8(info + 3);
        let (frame_reg, frame_offset) =
            (usize::from(frame_byte & 0x0f), u64::from(frame_byte >> 4));
        if version != 1 && version != 2 {
            return Err(stop(Why::UnknownUnwindInfo { version, code: 0 }));
        }
        let begin = image + u64::from(f.begin);
        let prolog_offset = if (begin..begin + prolog).contains(&pc) {
            pc - begin
        } else {
            if !chained && (count != 0 || flags & CHAININFO != 0) {
                let code = Code {
                    start: begin,
                    end: image + u64::from(f.end),
                };
                if let Some((ops, n)) = epilogue(&code, image, f, lookup, pc) {
                    return run_epilogue(regs, &ops[..n], stack, &at_start);
                }
            }
            u64::MAX
        };
        let slot = |i: usize| info + 4 + 2 * i as u64;
        if frame_reg != 0 && fpreg_in_effect(info, count, flags, prolog_offset) {
            frame = regs.gpr[frame_reg].wrapping_sub(frame_offset * 16);
        }
        let mut i = 0;
        while i < count {
            let (offset, op) = (u64::from(info_u8(slot(i))), info_u8(slot(i) + 1));
            let (code, op_info) = (op & 0x0f, op >> 4);
            let size = slots(code, op_info);
            if i + size > count {
                return Err(stop(Why::UnknownUnwindInfo { version, code }));
            }
            if prolog_offset >= offset {
                let reg = usize::from(op_info);
                let rsp = regs.gpr[RSP];
                match code {
                    // UWOP_PUSH_NONVOL
                    0 => {
                        regs.gpr[reg] = stack.read(rsp, Read::PushedRegister, &at_start)?;
                        regs.gpr[RSP] = regs.gpr[RSP].wrapping_add(8);
                    }
                    // UWOP_ALLOC_LARGE
                    1 => {
                        let size = if op_info != 0 {
                            u64::from(info_u32(slot(i + 1)))
                        } else {
                            u64::from(info_u16(slot(i + 1))) * 8
                        };
                        regs.gpr[RSP] = rsp.wrapping_add(size);
                    }
                    // UWOP_ALLOC_SMALL
                    2 => regs.gpr[RSP] = rsp.wrapping_add((u64::from(op_info) + 1) * 8),
                    // UWOP_SET_FPREG
                    3 => regs.gpr[RSP] = frame,
                    // UWOP_SAVE_NONVOL, UWOP_SAVE_NONVOL_FAR
                    4 | 5 => {
                        let off = if code == 4 {
                            u64::from(info_u16(slot(i + 1))) * 8
                        } else {
                            u64::from(info_u32(slot(i + 1)))
                        };
                        let at = frame.wrapping_add(off);
                        regs.gpr[reg] = stack.read(at, Read::SavedRegister, &at_start)?;
                    }
                    // UWOP_EPILOG (version 2; nothing to do), UWOP_SAVE_XMM128(_FAR):
                    // XMM registers are not reported, so not read.
                    6 | 8 | 9 => {}
                    // UWOP_PUSH_MACHFRAME, as the last code of an info that chains nothing.
                    10 if flags & CHAININFO == 0 && i + size == count => {
                        let at = if op_info != 0 {
                            rsp.wrapping_add(8)
                        } else {
                            rsp
                        };
                        regs.rip = stack.read(at, Read::MachineFrame, &at_start)?;
                        regs.gpr[RSP] =
                            stack.read(at.wrapping_add(24), Read::MachineFrame, &at_start)?;
                        machine_frame = true;
                    }
                    10 => {}
                    _ => return Err(stop(Why::UnknownUnwindInfo { version, code })),
                }
            }
            i += size;
        }
        if flags & CHAININFO == 0 {
            break;
        }
        let chain = info + 4 + ((count as u64 + 1) & !1) * 2;
        f = Function {
            begin: info_u32(chain),
            end: info_u32(chain + 4),
            unwind: info_u32(chain + 8),
        };
        chained = true;
    }
    if !machine_frame {
        regs.rip = stack.read(regs.gpr[RSP], Read::ReturnAddress, &at_start)?;
        regs.gpr[RSP] = regs.gpr[RSP].wrapping_add(8);
    }
    Ok(())
}

fn run_epilogue(
    regs: &mut Regs,
    ops: &[EpilogueOp],
    stack: &Stack,
    at_start: &Regs,
) -> Result<(), Stop> {
    for op in ops {
        let rsp = regs.gpr[RSP];
        match *op {
            EpilogueOp::Add(n) => regs.gpr[RSP] = rsp.wrapping_add_signed(n),
            EpilogueOp::Lea { base, disp } => {
                regs.gpr[RSP] = regs.gpr[base].wrapping_add_signed(disp)
            }
            EpilogueOp::Pop(reg) => {
                regs.gpr[reg] = stack.read(rsp, Read::EpiloguePop, at_start)?;
                regs.gpr[RSP] = regs.gpr[RSP].wrapping_add(8);
            }
            EpilogueOp::Ret(n) => {
                regs.rip = stack.read(rsp, Read::ReturnAddress, at_start)?;
                regs.gpr[RSP] = rsp.wrapping_add(8 + u64::from(n));
            }
        }
    }
    Ok(())
}

/// The system's function table entry covering `pc`, with its image's base.
fn lookup(pc: u64) -> Option<(u64, Function)> {
    let mut image = 0;
    // SAFETY: looks up the function table entry covering `pc`, if any; the
    // entry is copied before anything else runs.
    let entry = unsafe { RtlLookupFunctionEntry(pc, &mut image, null_mut()) };
    // SAFETY: a non-null entry is the system's, valid while its image is loaded.
    (!entry.is_null()).then(|| (image, Function::of(unsafe { &*entry })))
}

/// The return addresses of a thread's frames, from `context` up, by the
/// unwind data of each image (the Windows loader registered it for title
/// images too); code without unwind data (our thunks, leaf functions) is
/// taken to have its return address at `rsp`. The thread's stack is
/// `low..high`; reads are limited to `context.Rsp..high`, where every frame
/// of a sound walk lies (below, pages may be uncommitted or a guard page).
/// Pushes no more than `MAX_FRAMES` and does not allocate when `frames` (and
/// `regs`) have that capacity, since another thread may be suspended holding
/// the heap; nor does it print, for the same reason with the stderr lock.
/// With `regs`, each frame's nonvolatile registers as the unwind restores
/// them (rbx, rbp, rsi, rdi, r12-r15) are pushed beside its return address
/// (`VICTORY_STACKS_REGS`). Returns why the walk stopped short of the
/// thread's start, if it did; the caller [`note`]s it once the thread runs.
pub(crate) fn unwind_into(
    context: &CONTEXT,
    low: usize,
    high: usize,
    frames: &mut Vec<u64>,
    mut regs_out: Option<&mut Vec<[u64; 8]>>,
) -> Option<Stop> {
    let mut regs = Regs::of(context);
    let stack = Stack {
        low: (low as u64).max(regs.gpr[RSP]),
        high: high as u64,
    };
    frames.push(regs.rip);
    if let Some(r) = regs_out.as_deref_mut() {
        r.push(regs.nonvolatile());
    }
    while frames.len() < MAX_FRAMES {
        // Past the stack's base: the walk is through.
        if regs.gpr[RSP] >= stack.high {
            break;
        }
        let function = lookup(regs.rip);
        let image = function.map_or(0, |(image, _)| image);
        if let Err(stop) = step(&mut regs, image, function.map(|(_, f)| f), &stack, &lookup) {
            return Some(stop);
        }
        if regs.rip == 0 {
            break;
        }
        frames.push(regs.rip);
        if let Some(r) = regs_out.as_deref_mut() {
            r.push(regs.nonvolatile());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    //! Synthetic frames: an image of code and unwind info in a buffer, and a
    //! stack in another, both real memory, so the walk's reads are real
    //! reads and its bounds are what keeps it from faulting.

    use super::*;

    const RBP: usize = 5;
    const RBX: usize = 3;

    /// The test function, at 0x10: `push rbp` (0x10), `mov rbp, rsp` (0x11,
    /// prolog end 0x14), `xor ebp, ebp` (0x14), `jmp $` (0x16), `pop rbp`
    /// (0x18), `ret` (0x19).
    const CODE: [u8; 10] = [0x55, 0x48, 0x89, 0xe5, 0x31, 0xed, 0xeb, 0xfe, 0x5d, 0xc3];
    const BEGIN: u32 = 0x10;
    const INFO: u32 = 0x100;

    struct Image(Vec<u8>);

    impl Image {
        /// [`CODE`] at [`BEGIN`] with frame register rbp (offset 0) and the
        /// codes `SET_FPREG` at 4 and `PUSH_NONVOL rbp` at 1.
        fn framed() -> Self {
            let mut image = Self(vec![0; 0x200]);
            image.put(BEGIN, &CODE);
            image.info(INFO, (1, 0), 4, 5, &[op(4, 3, 0), op(1, 0, 5)]);
            image
        }

        fn put(&mut self, at: u32, bytes: &[u8]) {
            self.0[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
        }

        /// Unwind info at `at`: version and flags, prolog size, frame register
        /// (offset 0) and the code slots ([`op`], or a code's data).
        fn info(&mut self, at: u32, head: (u8, u8), prolog: u8, frame: u8, slots: &[[u8; 2]]) {
            let (version, flags) = head;
            let mut bytes = vec![version | (flags << 3), prolog, slots.len() as u8, frame];
            bytes.extend(slots.iter().flatten());
            self.put(at, &bytes);
        }

        fn base(&self) -> u64 {
            self.0.as_ptr() as u64
        }

        fn function(&self) -> Function {
            Function {
                begin: BEGIN,
                end: BEGIN + CODE.len() as u32,
                unwind: INFO,
            }
        }
    }

    /// A stack of `words`, and its bounds.
    struct Words(Vec<u64>);

    impl Words {
        fn at(&self, i: usize) -> u64 {
            self.0.as_ptr() as u64 + 8 * i as u64
        }

        fn stack(&self) -> Stack {
            Stack {
                low: self.at(0),
                high: self.at(self.0.len()),
            }
        }
    }

    /// An unwind code's slot: its prolog offset, the code and its info.
    fn op(offset: u8, code: u8, info: u8) -> [u8; 2] {
        [offset, code | (info << 4)]
    }

    fn no_lookup(_: u64) -> Option<(u64, Function)> {
        None
    }

    fn regs(rip: u64, rsp: u64, rbp: u64) -> Regs {
        let mut gpr = [0; 16];
        gpr[RSP] = rsp;
        gpr[RBP] = rbp;
        Regs { gpr, rip }
    }

    /// A thread suspended in a prologue after `push rbp`, before
    /// `mov rbp, rsp`: the frame register still holds the caller's value
    /// (here garbage), which the unwind must not use.
    #[test]
    fn a_frame_suspended_in_its_prologue_ignores_the_frame_register() {
        let image = Image::framed();
        let words = Words(vec![0x1111, 0xaaaa, 0]);
        let mut r = regs(image.base() + 0x11, words.at(0), 0);
        step(
            &mut r,
            image.base(),
            Some(image.function()),
            &words.stack(),
            &no_lookup,
        )
        .unwrap();
        assert_eq!(
            (r.rip, r.gpr[RSP], r.gpr[RBP]),
            (0xaaaa, words.at(2), 0x1111)
        );
    }

    /// In the body the frame register must point into the stack. When it
    /// does not (the body cleared it here; a guessed return address leaves
    /// the same), the walk stops at the read instead of reading address 0.
    #[test]
    fn a_frame_register_outside_the_stack_stops_the_walk() {
        let image = Image::framed();
        let words = Words(vec![0x1111, 0xaaaa, 0]);
        let mut r = regs(image.base() + 0x16, words.at(0), 0);
        let stop = step(
            &mut r,
            image.base(),
            Some(image.function()),
            &words.stack(),
            &no_lookup,
        );
        let want = Stop {
            rip: image.base() + 0x16,
            rsp: words.at(0),
            why: Why::Outside {
                what: Read::PushedRegister,
                at: 0,
            },
        };
        assert_eq!(stop, Err(want));
        // With the frame register sound, the same frame unwinds.
        let mut r = regs(image.base() + 0x16, words.at(0), words.at(0));
        step(
            &mut r,
            image.base(),
            Some(image.function()),
            &words.stack(),
            &no_lookup,
        )
        .unwrap();
        assert_eq!(
            (r.rip, r.gpr[RSP], r.gpr[RBP]),
            (0xaaaa, words.at(2), 0x1111)
        );
    }

    /// A saved register read through a frame register near 0: the read of
    /// 0x8 another fork's profiler faulted on.
    #[test]
    fn a_save_through_a_bad_frame_register_stops_the_walk() {
        let mut image = Image::framed();
        // SET_FPREG, SAVE_NONVOL rbx at frame + 1 x 8, both at 4; PUSH_NONVOL rbp at 1.
        image.info(
            INFO,
            (1, 0),
            4,
            5,
            &[op(4, 3, 0), op(4, 4, 3), [1, 0], op(1, 0, 5)],
        );
        let words = Words(vec![0x1111, 0x2222, 0xaaaa]);
        let mut r = regs(image.base() + 0x16, words.at(0), 0);
        let stop = step(
            &mut r,
            image.base(),
            Some(image.function()),
            &words.stack(),
            &no_lookup,
        );
        assert_eq!(
            stop.unwrap_err().why,
            Why::Outside {
                what: Read::SavedRegister,
                at: 8
            }
        );
        let mut r = regs(image.base() + 0x16, words.at(0), words.at(0));
        step(
            &mut r,
            image.base(),
            Some(image.function()),
            &words.stack(),
            &no_lookup,
        )
        .unwrap();
        assert_eq!(r.gpr[RBX], 0x2222);
    }

    /// In the epilogue only `rsp` is read from: a garbage frame register no
    /// longer matters.
    #[test]
    fn an_epilogue_pops_from_rsp() {
        let image = Image::framed();
        let words = Words(vec![0x1111, 0xaaaa, 0]);
        let mut r = regs(image.base() + 0x18, words.at(0), 0);
        step(
            &mut r,
            image.base(),
            Some(image.function()),
            &words.stack(),
            &no_lookup,
        )
        .unwrap();
        assert_eq!(
            (r.rip, r.gpr[RSP], r.gpr[RBP]),
            (0xaaaa, words.at(2), 0x1111)
        );
    }

    /// `add $0x10, %rsp; pop %rbx; ret` and `lea 0x10(%rbp), %rsp; pop %rbx; ret`.
    #[test]
    fn epilogues_with_add_and_lea() {
        let words = Words(vec![0, 0, 0x3333, 0xbbbb, 0]);
        let add: [u8; 6] = [0x48, 0x83, 0xc4, 0x10, 0x5b, 0xc3];
        let lea: [u8; 6] = [0x48, 0x8d, 0x65, 0x10, 0x5b, 0xc3];
        for (code, rbp) in [(add, 0), (lea, words.at(0))] {
            let mut image = Image(vec![0; 0x200]);
            image.put(BEGIN, &code);
            image.info(INFO, (1, 0), 0, 0, &[op(0, 2, 0)]);
            let f = Function {
                begin: BEGIN,
                end: BEGIN + 6,
                unwind: INFO,
            };
            let mut r = regs(image.base() + u64::from(BEGIN), words.at(0), rbp);
            step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup).unwrap();
            assert_eq!(
                (r.rip, r.gpr[RSP], r.gpr[RBX]),
                (0xbbbb, words.at(4), 0x3333)
            );
        }
    }

    /// A return address past the stack's base stops the walk.
    #[test]
    fn a_return_address_past_the_base_stops_the_walk() {
        let image = Image::framed();
        let words = Words(vec![0x1111]);
        let mut r = regs(image.base() + 0x11, words.at(0), 0);
        let stop = step(
            &mut r,
            image.base(),
            Some(image.function()),
            &words.stack(),
            &no_lookup,
        );
        let want = Why::Outside {
            what: Read::ReturnAddress,
            at: words.at(1),
        };
        assert_eq!(stop.unwrap_err().why, want);
        // Code without unwind data: its return address is at rsp.
        let mut r = regs(0x1234, words.at(1), 0);
        assert!(step(&mut r, 0, None, &words.stack(), &no_lookup).is_err());
        let mut r = regs(0x1234, words.at(0), 0);
        step(&mut r, 0, None, &words.stack(), &no_lookup).unwrap();
        assert_eq!((r.rip, r.gpr[RSP]), (0x1111, words.at(1)));
    }

    /// `PUSH_MACHFRAME`: rip at rsp, rsp at rsp + 24 (+ 8 with an error code).
    #[test]
    fn a_machine_frame_restores_rip_and_rsp() {
        let words = Words(vec![0xdead, 0xcccc, 0, 0, 0x7000, 0]);
        for (info, rip) in [(0, 0xdead), (1, 0xcccc)] {
            let mut image = Image(vec![0; 0x200]);
            image.put(BEGIN, &[0x90; 4]);
            image.info(INFO, (1, 0), 0, 0, &[op(0, 10, info)]);
            let f = Function {
                begin: BEGIN,
                end: BEGIN + 4,
                unwind: INFO,
            };
            let mut r = regs(image.base() + u64::from(BEGIN) + 1, words.at(0), 0);
            step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup).unwrap();
            let rsp = if info == 0 { 0 } else { 0x7000 };
            assert_eq!((r.rip, r.gpr[RSP]), (rip, rsp));
        }
    }

    /// Chained info restarts with the chained entry; a chain that loops stops.
    #[test]
    fn chains_are_followed_and_loops_stop() {
        let words = Words(vec![0x1111, 0xaaaa, 0]);
        let mut image = Image(vec![0; 0x200]);
        image.put(BEGIN, &[0x90; 4]);
        // The fragment's info chains to the main function's (push rbp).
        image.info(INFO, (1, CHAININFO), 0, 0, &[]);
        image.put(INFO + 4, &[0x40, 0, 0, 0, 0x44, 0, 0, 0, 0x20, 0x01, 0, 0]);
        image.info(0x120, (1, 0), 1, 0, &[op(1, 0, 5)]);
        let f = Function {
            begin: BEGIN,
            end: BEGIN + 4,
            unwind: INFO,
        };
        let mut r = regs(image.base() + u64::from(BEGIN) + 2, words.at(0), 0);
        step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup).unwrap();
        assert_eq!((r.rip, r.gpr[RBP]), (0xaaaa, 0x1111));
        // Chained to itself.
        image.put(INFO + 4, &[0x10, 0, 0, 0, 0x14, 0, 0, 0, 0x00, 0x01, 0, 0]);
        let mut r = regs(image.base() + u64::from(BEGIN) + 2, words.at(0), 0);
        let stop = step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup);
        assert_eq!(stop.unwrap_err().why, Why::ChainTooDeep);
    }

    /// The frame base is fixed across a chain: the parent's `SAVE_NONVOL` reads
    /// at the paused `rsp` plus its offset, not at the `rsp` the fragment's
    /// `ALLOC_SMALL` leaves (that would read the 0x4444 slot).
    #[test]
    fn frame_base_is_fixed_across_a_chain() {
        let words = Words(vec![0, 0x2222, 0xaaaa, 0x4444, 0]);
        let mut image = Image(vec![0; 0x200]);
        image.put(BEGIN, &[0x90; 4]);
        // The fragment: ALLOC_SMALL 0x10, the padding slot to an even count,
        // then the chain to the main function (0x40..0x44, info 0x120).
        image.info(INFO, (1, CHAININFO), 0, 0, &[op(0, 2, 1)]);
        image.put(INFO + 8, &[0x40, 0, 0, 0, 0x44, 0, 0, 0, 0x20, 0x01, 0, 0]);
        // The main function: SAVE_NONVOL rbx at frame + 1 x 8, no frame register.
        image.info(0x120, (1, 0), 0, 0, &[op(0, 4, RBX as u8), [1, 0]]);
        let f = Function {
            begin: BEGIN,
            end: BEGIN + 4,
            unwind: INFO,
        };
        let mut r = regs(image.base() + u64::from(BEGIN) + 2, words.at(0), 0);
        step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup).unwrap();
        assert_eq!(
            (r.rip, r.gpr[RSP], r.gpr[RBX]),
            (0xaaaa, words.at(3), 0x2222)
        );
    }

    /// A fragment with no codes of its own, chained to its main function,
    /// paused in its epilogue `add $0x10, %rsp; pop %rbx; ret`: the epilogue is
    /// interpreted. Applying the parent's codes instead (ALLOC_SMALL 0x10,
    /// PUSH_NONVOL rbx) is right only at the `add`; after it, they would
    /// count the allocation twice.
    #[test]
    fn a_code_less_chained_fragment_paused_in_its_epilogue() {
        let mut image = Image(vec![0; 0x200]);
        image.put(BEGIN, &[0x48, 0x83, 0xc4, 0x10, 0x5b, 0xc3]);
        image.info(INFO, (1, CHAININFO), 0, 0, &[]);
        image.put(INFO + 4, &[0x40, 0, 0, 0, 0x50, 0, 0, 0, 0x20, 0x01, 0, 0]);
        image.info(0x120, (1, 0), 6, 0, &[op(6, 2, 1), op(2, 0, RBX as u8)]);
        let f = Function {
            begin: BEGIN,
            end: BEGIN + 6,
            unwind: INFO,
        };
        // At the add: rsp at the allocation. At the pop and the ret: past it.
        let at_add = Words(vec![0, 0, 0x3333, 0xbbbb, 0, 0x5555, 0xcccc]);
        let after = Words(vec![0x3333, 0xbbbb, 0, 0x5555, 0xcccc]);
        for (pc, words, rbx) in [(0, &at_add, 0), (4, &after, 0), (5, &after, 0x7777)] {
            let rsp = if pc == 5 { words.at(1) } else { words.at(0) };
            let mut r = regs(image.base() + u64::from(BEGIN) + pc, rsp, 0);
            r.gpr[RBX] = rbx;
            step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup).unwrap();
            let want_rsp = if pc == 0 { words.at(4) } else { words.at(2) };
            let want_rbx = if pc == 5 { 0x7777 } else { 0x3333 };
            assert_eq!(
                (r.rip, r.gpr[RSP], r.gpr[RBX]),
                (0xbbbb, want_rsp, want_rbx),
                "paused at +{pc}"
            );
        }
    }

    /// A prologue that saves rbx with a `mov` before it sets the frame
    /// register: `push rbp` (1), `sub $0x20, %rsp` (5), `mov %rbx, 0x10(%rsp)`
    /// (10), `lea (%rsp), %rbp` (14). Paused between the `mov` and the `lea`,
    /// rbp still holds the caller's value, so the save is read at `rsp` + 0x10;
    /// in the body, at rbp + 0x10.
    #[test]
    fn a_save_before_set_fpreg_reads_from_rsp() {
        let mut image = Image(vec![0; 0x200]);
        image.put(BEGIN, &[0x90; 0x14]);
        image.info(
            INFO,
            (1, 0),
            14,
            5,
            &[
                op(14, 3, 0),
                op(10, 4, RBX as u8),
                [2, 0],
                op(5, 2, 3),
                op(1, 0, RBP as u8),
            ],
        );
        let f = Function {
            begin: BEGIN,
            end: BEGIN + 0x14,
            unwind: INFO,
        };
        let words = Words(vec![0, 0, 0x2222, 0x3333, 0x1111, 0xaaaa, 0]);
        let want = (0xaaaa, words.at(6), 0x1111, 0x2222);
        // In the prologue: the caller's rbp is outside the stack, or inside it
        // at the wrong place (it would read the 0x3333 slot).
        for caller_rbp in [0, words.at(1)] {
            let mut r = regs(
                image.base() + u64::from(BEGIN) + 10,
                words.at(0),
                caller_rbp,
            );
            step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup).unwrap();
            assert_eq!((r.rip, r.gpr[RSP], r.gpr[RBP], r.gpr[RBX]), want);
        }
        // In the body the frame register is set and used.
        let mut r = regs(
            image.base() + u64::from(BEGIN) + 14,
            words.at(0),
            words.at(0),
        );
        step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup).unwrap();
        assert_eq!((r.rip, r.gpr[RSP], r.gpr[RBP], r.gpr[RBX]), want);
    }

    /// An entry, or a chained one, without unwind info stops the walk instead
    /// of reading the image's first bytes as unwind info.
    #[test]
    fn an_entry_without_unwind_info_stops_the_walk() {
        let words = Words(vec![0x1111, 0xaaaa]);
        let mut image = Image(vec![0; 0x200]);
        // The image's first bytes read as unwind info would pass (version 1,
        // no codes): the walk must not get that far.
        image.info(0, (1, 0), 0, 0, &[]);
        image.put(BEGIN, &[0x90; 4]);
        image.info(INFO, (1, CHAININFO), 0, 0, &[]);
        image.put(INFO + 4, &[0x40, 0, 0, 0, 0x44, 0, 0, 0, 0, 0, 0, 0]);
        let want = Why::UnknownUnwindInfo {
            version: 0,
            code: 0,
        };
        for unwind in [0, INFO] {
            let f = Function {
                begin: BEGIN,
                end: BEGIN + 4,
                unwind,
            };
            let mut r = regs(image.base() + u64::from(BEGIN) + 1, words.at(0), 0);
            let stop = step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup);
            assert_eq!(stop.unwrap_err().why, want, "unwind {unwind:#x}");
        }
    }

    /// Versions and codes the ABI does not define stop the walk.
    #[test]
    fn unknown_unwind_info_stops_the_walk() {
        let words = Words(vec![0x1111, 0xaaaa]);
        for (version, code, want) in [(3, 2, (3, 0)), (1, 7, (1, 7)), (1, 12, (1, 12))] {
            let mut image = Image(vec![0; 0x200]);
            image.put(BEGIN, &[0x90; 4]);
            image.info(INFO, (version, 0), 0, 0, &[op(0, code, 0)]);
            let f = Function {
                begin: BEGIN,
                end: BEGIN + 4,
                unwind: INFO,
            };
            let mut r = regs(image.base() + u64::from(BEGIN) + 1, words.at(0), 0);
            let stop = step(&mut r, image.base(), Some(f), &words.stack(), &no_lookup);
            let (version, code) = want;
            assert_eq!(
                stop.unwrap_err().why,
                Why::UnknownUnwindInfo { version, code }
            );
        }
    }

    /// A jump back into the function is no epilogue (and `jmp $` does not
    /// spin the decoder); a jump out of it ends one, as a tail call.
    #[test]
    fn jumps_inside_the_function_are_no_epilogue() {
        let image = Image::framed();
        let code = Code {
            start: image.base() + u64::from(BEGIN),
            end: image.base() + u64::from(BEGIN) + CODE.len() as u64,
        };
        let f = image.function();
        assert!(epilogue(&code, image.base(), f, &no_lookup, code.start + 6).is_none());
        let mut tail = Image(vec![0; 0x200]);
        tail.put(BEGIN, &[0x5d, 0xe9, 0x00, 0x01, 0x00, 0x00]);
        let code = Code {
            start: tail.base() + u64::from(BEGIN),
            end: tail.base() + u64::from(BEGIN) + 6,
        };
        let f = Function {
            begin: BEGIN,
            end: BEGIN + 6,
            unwind: INFO,
        };
        let (ops, n) = epilogue(&code, tail.base(), f, &no_lookup, code.start).unwrap();
        assert!(matches!(
            ops[..n],
            [EpilogueOp::Pop(RBP), EpilogueOp::Ret(0)]
        ));
        // Bytes past the function's end are not read.
        let short = Code {
            start: code.start,
            end: code.start + 3,
        };
        assert!(epilogue(&short, tail.base(), f, &no_lookup, code.start).is_none());
    }
}

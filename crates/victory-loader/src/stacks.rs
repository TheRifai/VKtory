//! Where every thread is: `VICTORY_STACKS=<seconds>[,<seconds>...]` prints
//! each thread's unwound stack as `module+rva` that many seconds after
//! [`dump_stacks_on_schedule`], to find what a title waits on.

use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT_FULL_AMD64, GetThreadContext};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, ResumeThread,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::locate;
use crate::unwind::{Aligned16, MAX_FRAMES, Stop, note, stops, unwind_into};

/// Reads `VICTORY_STACKS` and, if set, starts a thread that prints every
/// thread's stack at each listed time (seconds from now).
pub fn dump_stacks_on_schedule() {
    let Ok(list) = std::env::var("VICTORY_STACKS") else {
        return;
    };
    let times = schedule(&list);
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for at in times {
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

/// The times in a `VICTORY_STACKS` list (seconds, comma-separated), in
/// order. Negative times are now; times no `Duration` holds (`inf`, `NaN`,
/// `1e20`) are left out instead of panicking the dump thread.
fn schedule(list: &str) -> Vec<std::time::Duration> {
    let mut times: Vec<_> = list
        .split(',')
        .filter_map(|t| t.trim().parse::<f64>().ok())
        .filter(|t| !t.is_nan())
        .filter_map(|t| std::time::Duration::try_from_secs_f64(t.max(0.0)).ok())
        .collect();
    times.sort();
    times
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// The ids of this process's threads but the caller's.
pub(crate) fn other_threads() -> Vec<u32> {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut ids = Vec::new();
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    ids
}

/// Prints every other thread's stack to stderr. Each thread is suspended
/// only while its context is read and unwound into a buffer allocated
/// beforehand (it may hold the heap lock).
pub fn dump_stacks() {
    let ids = other_threads();
    eprintln!("VIctory: stacks of {} threads", ids.len());
    for id in ids {
        // SAFETY: opens a thread of our own process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        if thread.is_null() {
            continue;
        }
        let (frames, regs, stop, (priority, base, affinity)) = frames_with_regs(thread);
        eprintln!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base}) affinity {affinity:#x}",
            name_of(thread),
            locate(start_of(thread))
        );
        let with_regs = std::env::var_os("VICTORY_STACKS_REGS").is_some();
        for (i, pc) in frames.into_iter().enumerate() {
            eprintln!("    #{i:<2} {}", locate(pc as usize));
            if with_regs && let Some(r) = regs.get(i) {
                // rbx rbp rsi rdi r12-r15, and the qword each points at when readable.
                let shown: Vec<String> = r.iter().map(|&v| match peek(v) {
                    Some(at) => format!("{v:#x}[{at:#x}]"),
                    None => format!("{v:#x}"),
                }).collect();
                eprintln!("        rbx rbp rsi rdi r12-15: {}", shown.join(" "));
            }
        }
        if let Some(stop) = stop {
            eprintln!("    (the walk stopped: {stop})");
        }
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
    }
    if let Some(stops) = stops() {
        eprintln!("VIctory: {stops}");
    }
}

/// The thread's frames and its current and base scheduling priority (0-31).
pub(crate) fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32, usize)) {
    let (frames, _, _, info) = frames_with_regs(thread);
    (frames, info)
}

/// [`frames_of`], with each frame's nonvolatile registers as the unwind restores them, and why
/// the walk stopped short of the thread's start, if it did (already [`note`]d).
fn frames_with_regs(thread: HANDLE) -> (Vec<u64>, Vec<[u64; 8]>, Option<Stop>, (i32, i32, usize)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    let mut regs = Vec::with_capacity(MAX_FRAMES);
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // Suspended first: a running thread may exit and free its TEB between
    // the query and the read below.
    // SAFETY: a thread of this process that is not this one.
    if unsafe { SuspendThread(thread) } == u32::MAX {
        return (frames, regs, None, (0, 0, 0));
    }
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        // SAFETY: suspended above.
        unsafe { ResumeThread(thread) };
        return (frames, regs, None, (0, 0, 0));
    }
    // SAFETY: the TEB of a suspended thread of this process: its NT_TIB
    // holds the stack base at +8 and the stack limit at +0x10.
    let (high, low) = unsafe { (info.teb.add(1).read(), info.teb.add(2).read()) };
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned16(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // SAFETY: reads and resumes the thread suspended above; nothing until
    // the resume allocates, prints or takes a lock the thread could hold
    // besides the function table lookup's own.
    let stop = unsafe {
        let stop = if GetThreadContext(thread, &mut context.0) != 0 {
            unwind_into(&context.0, low, high, &mut frames, Some(&mut regs))
        } else {
            None
        };
        ResumeThread(thread);
        stop
    };
    if let Some(stop) = &stop {
        note(stop);
    }
    (frames, regs, stop, (info.priority, info.base_priority, info.affinity))
}

/// The qword at `at`, if this process can read it.
fn peek(at: u64) -> Option<u64> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if at < 0x10000 || !at.is_multiple_of(8) {
        return None;
    }
    let mut v = 0u64;
    let mut got = 0usize;
    // SAFETY: ReadProcessMemory fails instead of faulting on unreadable memory.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const std::ffi::c_void, (&raw mut v).cast(), 8, &mut got) };
    (ok != 0 && got == 8).then_some(v)
}

pub(crate) fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

pub(crate) fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unwind::{Read, Why};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        IMAGE_RUNTIME_FUNCTION_ENTRY, RtlAddFunctionTable, RtlDeleteFunctionTable,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::{
        CreateThread, INFINITE, TerminateThread, WaitForSingleObject,
    };

    #[test]
    fn another_threads_stack_unwinds_to_its_start() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let parked = std::thread::spawn(move || {
            // SAFETY: plain query.
            tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            stop_rx.recv().ok();
        });
        let id = rx.recv().unwrap();
        // SAFETY: a thread of this process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        assert!(!thread.is_null());
        let (frames, _) = frames_of(thread);
        // Waiting in the kernel, several frames down from the thread start.
        assert!(frames.len() >= 3, "{frames:?}");
        assert!(start_of(thread) != 0);
        // SAFETY: opened above.
        unsafe { CloseHandle(thread) };
        dump_stacks();
        stop_tx.send(()).unwrap();
        parked.join().unwrap();
    }

    /// Code of our own, with unwind data registered like a JIT's: two
    /// callers (`push rbp; sub rsp, 0x20; xor ebp, ebp; call; nop; add rsp,
    /// 0x20; pop rbp; ret`) at 0x00 and 0x20, each calling a function that
    /// spins with `jmp $`, one in its prologue (0x40: `push rbp; jmp $; mov
    /// rbp, rsp`), one in its body after clearing its frame register (0x80:
    /// `push rbp; mov rbp, rsp; xor ebp, ebp; jmp $`).
    struct Spinners {
        base: *mut c_void,
        table: *const IMAGE_RUNTIME_FUNCTION_ENTRY,
    }

    impl Spinners {
        const IN_PROLOGUE: usize = 0x00;
        const IN_BODY: usize = 0x20;

        fn new() -> Self {
            let mut code = [0u8; 0x200];
            let caller = |target: usize, at: usize, code: &mut [u8; 0x200]| {
                let rel = (target as i32 - (at as i32 + 0x0c)).to_le_bytes();
                let bytes = [
                    0x55, 0x48, 0x83, 0xec, 0x20, 0x31, 0xed, 0xe8, rel[0], rel[1], rel[2],
                    rel[3], 0x90, 0x48, 0x83, 0xc4, 0x20, 0x5d, 0xc3,
                ];
                code[at..at + bytes.len()].copy_from_slice(&bytes);
            };
            caller(0x40, Self::IN_PROLOGUE, &mut code);
            caller(0x80, Self::IN_BODY, &mut code);
            code[0x40..0x48].copy_from_slice(&[0x55, 0xeb, 0xfe, 0x48, 0x89, 0xe5, 0x5d, 0xc3]);
            code[0x80..0x8a]
                .copy_from_slice(&[0x55, 0x48, 0x89, 0xe5, 0x31, 0xed, 0xeb, 0xfe, 0x5d, 0xc3]);
            // Unwind info (version 1): the callers' ALLOC_SMALL 0x20 at 5 and
            // PUSH_NONVOL rbp at 1; the spinners' frame register rbp with
            // SET_FPREG at 6 (prologue) or 4 (body) and PUSH_NONVOL rbp at 1.
            code[0x100..0x108].copy_from_slice(&[1, 5, 2, 0, 5, 0x32, 1, 0x50]);
            code[0x110..0x118].copy_from_slice(&[1, 6, 2, 5, 6, 0x03, 1, 0x50]);
            code[0x120..0x128].copy_from_slice(&[1, 4, 2, 5, 4, 0x03, 1, 0x50]);
            let entries: [[u32; 3]; 4] =
                [[0x00, 0x13, 0x100], [0x20, 0x33, 0x100], [0x40, 0x48, 0x110], [0x80, 0x8a, 0x120]];
            for (i, entry) in entries.iter().enumerate() {
                for (j, word) in entry.iter().enumerate() {
                    let at = 0x140 + 12 * i + 4 * j;
                    code[at..at + 4].copy_from_slice(&word.to_le_bytes());
                }
            }
            // SAFETY: a fresh allocation of ours, written whole, then made
            // executable; the table inside it lives as long as it.
            unsafe {
                let base = VirtualAlloc(null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
                assert!(!base.is_null());
                std::ptr::copy_nonoverlapping(code.as_ptr(), base.cast::<u8>(), code.len());
                let mut old = 0;
                assert!(VirtualProtect(base, 0x1000, PAGE_EXECUTE_READ, &mut old) != 0);
                let table = base.cast::<u8>().add(0x140).cast::<IMAGE_RUNTIME_FUNCTION_ENTRY>();
                assert!(RtlAddFunctionTable(table, 4, base as u64));
                Self { base, table }
            }
        }

        /// A thread started at `start`, once it spins at `spin`.
        fn spin(&self, start: usize, spin: usize) -> HANDLE {
            let at = self.base as usize;
            // SAFETY: `start` is one of the callers above, which take any
            // argument and never return.
            let thread = unsafe {
                let start: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(at + start);
                CreateThread(null(), 0, Some(start), null(), 0, null_mut())
            };
            assert!(!thread.is_null());
            for _ in 0..2000 {
                // SAFETY: zeroed is a valid CONTEXT.
                let mut context = Aligned16(unsafe { std::mem::zeroed() });
                context.0.ContextFlags = CONTEXT_FULL_AMD64;
                // SAFETY: a thread of ours, suspended while its context is read.
                let rip = unsafe {
                    SuspendThread(thread);
                    let known = GetThreadContext(thread, &mut context.0) != 0;
                    ResumeThread(thread);
                    if known { context.0.Rip as usize } else { 0 }
                };
                if rip == at + spin {
                    return thread;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            panic!("the thread never reached {spin:#x}");
        }

        fn end(&self, thread: HANDLE) {
            // SAFETY: a thread of ours that spins in our code and holds nothing.
            unsafe {
                TerminateThread(thread, 0);
                WaitForSingleObject(thread, INFINITE);
                CloseHandle(thread);
            }
        }
    }

    impl Drop for Spinners {
        fn drop(&mut self) {
            // SAFETY: registered and allocated in `new`; no thread runs the code.
            unsafe {
                RtlDeleteFunctionTable(self.table);
                VirtualFree(self.base, 0, MEM_RELEASE);
            }
        }
    }

    /// A thread suspended in a prologue, its frame register cleared by the
    /// caller: the walk ignores the frame register there, and goes on
    /// through the caller to the thread's start.
    #[test]
    fn a_thread_suspended_in_a_prologue_unwinds() {
        let code = Spinners::new();
        let thread = code.spin(Spinners::IN_PROLOGUE, 0x41);
        let (frames, _, stop, _) = frames_with_regs(thread);
        code.end(thread);
        let at = code.base as u64;
        assert_eq!(stop, None, "{frames:x?}");
        assert_eq!(frames[..2], [at + 0x41, at + 0x0c], "{frames:x?}");
        assert!(frames.len() >= 3, "{frames:x?}");
    }

    /// A thread suspended in a body whose frame register is 0: the system's
    /// unwinder would read address 0 there; the walk stops instead.
    #[test]
    fn a_frame_register_outside_the_stack_stops_a_walk() {
        let code = Spinners::new();
        let thread = code.spin(Spinners::IN_BODY, 0x86);
        let (frames, _, stop, _) = frames_with_regs(thread);
        code.end(thread);
        let at = code.base as u64;
        assert_eq!(frames, [at + 0x86]);
        let stop = stop.expect("a stop");
        assert_eq!(stop.rip, at + 0x86);
        assert_eq!(stop.why, Why::Outside { what: Read::PushedRegister, at: 0 });
        assert!(stops().is_some());
    }

    /// Times no `Duration` holds are left out instead of panicking the dump
    /// thread (`from_secs_f64` panicked on `inf`); the rest come in order.
    #[test]
    fn schedules_skip_times_out_of_range() {
        let secs = |list| {
            schedule(list)
                .iter()
                .map(|d| d.as_secs_f64())
                .collect::<Vec<_>>()
        };
        assert_eq!(secs("30, 5,x,-2,inf,NaN,1e20"), [0.0, 5.0, 30.0]);
        assert!(schedule("").is_empty());
    }
}

//! The tint fix, on a loop of our own with the same shape (a made-up image), and on the title's
//! function itself when the executable is there (`realtitle`).

use super::*;
use crate::title_fixes::{realtitle, testimage::TestImage};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Our own lookup: key in ecx, table in rdx, last group in r8d, first group in r9d, and where to
/// write 1 when the key is found. It only looks at a group's first slot after a tag matched, so a
/// wrong key there takes the second way to the next group, with rbx changed. Frame and registers
/// as in the title's function.
#[rustfmt::skip]
const LOOKUP: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, // push r15 .. rbx
    0x48, 0x83, 0xec, 0x28, // sub rsp, 0x28
    0x45, 0x89, 0xc2, // mov r10d, r8d
    0x48, 0x8b, 0xb4, 0x24, 0x90, 0, 0, 0, // mov rsi, [rsp+0x90]
    0x44, 0x89, 0xc8, // mov eax, r9d
    0xc5, 0xf9, 0x6e, 0xc1, 0xc4, 0xe2, 0x79, 0x78, 0xc0, // xmm0 = 16 times cl
    // HEAD:
    0x44, 0x21, 0xd0, // and eax, r10d
    0x48, 0x8d, 0x1c, 0xc0, 0x48, 0xc1, 0xe3, 0x04, // rbx = rax * 144
    0xc5, 0xf9, 0x74, 0x0c, 0x1a, 0xc5, 0x79, 0xd7, 0xd9, // r11d = which tags are cl
    0x45, 0x85, 0xdb, 0x74, 0x10, // none: STEP
    0x48, 0x01, 0xd3, 0x39, 0x4b, 0x10, 0x75, 0x08, // rbx += rdx; key [rbx+0x10] is not ecx: STEP
    0xc7, 0x06, 1, 0, 0, 0, 0xeb, 0x07, // mov dword [rsi], 1; jmp EXIT
    // STEP:
    0xff, 0xc0, 0xe9, 0xd0, 0xff, 0xff, 0xff, // inc eax; jmp HEAD
    // EXIT:
    0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5d, 0x5f, 0x5e, // add rsp, 0x28; pop rbx, rbp, rdi, rsi
    0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41, 0x5f, 0xc3, // pop r12 .. r15; ret
];
const AT: usize = 0x1000;
const SITES: TintLookup = TintLookup {
    step: AT + 0x50,
    step_bytes: [0xff, 0xc0, 0xe9, 0xd0, 0xff, 0xff, 0xff],
    head: AT + 0x27,
    exit: AT + 0x57,
    exit_bytes: [0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41, 0x5f, 0xc3],
};
type Lookup = extern "system" fn(u32, *const Group, u32, u32, *mut u32);

const EMPTY: u8 = 0x80;
const DELETED: u8 = 0xfe;
const OTHER: u8 = 0x33;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Group {
    tags: [u8; 16],
    slots: [[u32; 2]; 16],
}
const FULL: Group = Group { tags: [OTHER; 16], slots: [[0; 2]; 16] };

/// The counts are one for the process: one test at a time reads them.
static ONE: Mutex<()> = Mutex::new(());

fn image() -> TestImage {
    TestImage::new(0x10000, &[(AT, LOOKUP)])
}

/// Looks `key` up from group 0 on a thread of its own: whether it was found, or `None` when the
/// lookup did not end in time (the key is then put in the table, which ends it).
fn look_up(image: &TestImage, key: u32, table: &mut [Group]) -> Option<bool> {
    // SAFETY: `LOOKUP` is a function of this type.
    let lookup: Lookup = unsafe { std::mem::transmute(image.base() + AT) };
    let (last, at) = (table.len() as u32 - 1, table.as_mut_ptr() as usize);
    ends_in_time(
        move || {
            let mut found = 0;
            lookup(key, at as *const Group, last, 0, &mut found);
            found == 1
        },
        || {
            // SAFETY: the table lives until the thread ended; the loop reads these bytes anew each turn.
            unsafe {
                let group = at as *mut Group;
                (&raw mut (*group).slots[0][0]).write_volatile(key);
                (&raw mut (*group).tags[0]).write_volatile(key as u8);
            }
        },
    )
}

/// `run` on a thread of its own: its result, or `None` if it was still going after a quarter of a
/// second, once `end_it` made it end.
fn ends_in_time<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static, end_it: impl FnOnce()) -> Option<T> {
    static DONE: AtomicBool = AtomicBool::new(false);
    DONE.store(false, Relaxed);
    let thread = std::thread::spawn(move || {
        let result = run();
        DONE.store(true, Relaxed);
        result
    });
    for _ in 0..50 {
        if DONE.load(Relaxed) {
            return Some(thread.join().unwrap());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    end_it();
    thread.join().unwrap();
    None
}

/// A table of four groups: the third has an empty slot, `key` is behind it or nowhere.
fn table(third: u8) -> Vec<Group> {
    let mut t = vec![FULL; 4];
    t[2].tags[9] = third;
    t
}

#[test]
fn a_missing_key_never_ends_without_the_fix_and_ends_with_it() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let i = image();
    assert_eq!(look_up(&i, 0x11, &mut table(EMPTY)), None, "stock");
    // SAFETY: `i` is the image `SITES` belong to, and nothing runs in it.
    unsafe { install(i.base(), &SITES) }.unwrap();
    let before = MISSING.count.load(Relaxed);
    assert_eq!(look_up(&i, 0x11, &mut table(EMPTY)), Some(false));
    assert_eq!(MISSING.count.load(Relaxed), before + 1);
    assert_eq!(MISSING.key.load(Relaxed), 0x11);
}

#[test]
fn a_key_in_the_table_is_found_as_before() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    for fixed in [false, true] {
        let i = image();
        if fixed {
            // SAFETY: as above.
            unsafe { install(i.base(), &SITES) }.unwrap();
        }
        let before = MISSING.count.load(Relaxed);
        // In the third group: behind full groups, behind a deleted slot, and behind a slot with the
        // same tag and another key (the way to the next group with rbx changed).
        for (first_tag, first_key) in [(OTHER, 0), (DELETED, 0), (0x11, 0x99)] {
            let mut t = table(EMPTY);
            (t[0].tags[0], t[0].slots[0][0]) = (first_tag, first_key);
            (t[2].tags[0], t[2].slots[0][0]) = (0x11, 0x11);
            assert_eq!(look_up(&i, 0x11, &mut t), Some(true), "fixed {fixed}, first tag {first_tag:#x}");
        }
        assert_eq!(MISSING.count.load(Relaxed), before, "nothing was missing");
    }
}

/// A slot whose key was taken out is not an empty one: the key may be behind it.
#[test]
fn a_deleted_slot_does_not_end_the_lookup() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let i = image();
    // SAFETY: as above.
    unsafe { install(i.base(), &SITES) }.unwrap();
    assert_eq!(look_up(&i, 0x11, &mut table(DELETED)), None);
}

#[test]
fn off_changes_nothing() {
    let i = image();
    let before = i.read(0, 0x10000);
    // SAFETY: as above.
    assert!(unsafe { start(i.base(), Some(&SITES)) }.is_none());
    assert!(i.read(0, 0x10000) == before, "something was written");
}

#[test]
fn one_other_byte_at_either_place_and_nothing_is_written() {
    for changed in [SITES.step, SITES.step + 6, SITES.exit, SITES.exit + 16] {
        let i = image();
        i.write(changed, &[0xcc]);
        let before = i.read(0, 0x10000);
        // SAFETY: as above.
        assert!(unsafe { install(i.base(), &SITES) }.is_err(), "{changed:#x}");
        assert!(i.read(0, 0x10000) == before, "{changed:#x}: something was written");
    }
}

/// Where the stub is, from the jump at the fix's place.
fn stub_at(base: usize, sites: &TintLookup) -> usize {
    let at = base + sites.step;
    // SAFETY: mapped code; the fix is in place.
    let now = unsafe { std::slice::from_raw_parts(at as *const u8, 7) };
    assert_eq!((now[0], &now[5..]), (0xe9, &[0x66, 0x90][..]));
    (at + 5).wrapping_add_signed(i32::from_le_bytes(now[1..5].try_into().unwrap()) as isize)
}

/// A stack walk from any instruction of the stub reaches the lookup's caller, with its registers.
#[test]
fn a_stack_walk_from_the_stub_reaches_the_caller() {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    #[repr(align(16))]
    struct Aligned(CONTEXT);

    let i = image();
    // SAFETY: as above.
    unsafe { install(i.base(), &SITES) }.unwrap();
    let stub = stub_at(i.base(), &SITES);
    // As the function's entry leaves it: 0x28 bytes, rbx rbp rdi rsi r12 r13 r14 r15, the return address.
    let mut stack = [0u64; 32];
    for (n, v) in stack[5..14].iter_mut().enumerate() {
        *v = 0x100 + n as u64;
    }
    // The stub's instructions, both ways out.
    for offset in [0, 4, 8, 0xd, 0x12, 0x16, 0x19, 0x1b, 0x1d, 0x27, 0x2a, 0x34, 0x38, 0x3b, 0x45] {
        // SAFETY: plain data, all zero is valid.
        let mut c = Aligned(unsafe { std::mem::zeroed() });
        c.0.Rip = (stub + offset) as u64;
        c.0.Rsp = stack.as_ptr() as u64;
        let (mut image_base, mut handler, mut frame) = (0u64, std::ptr::null_mut(), 0u64);
        // SAFETY: reads the function tables and our made-up stack only.
        unsafe {
            let entry = RtlLookupFunctionEntry(c.0.Rip, &mut image_base, std::ptr::null_mut());
            assert!(!entry.is_null(), "{offset:#x}: no unwind information");
            RtlVirtualUnwind(
                UNW_FLAG_NHANDLER, image_base, c.0.Rip, entry, &mut c.0, &mut handler, &mut frame, std::ptr::null_mut(),
            );
        }
        let c = &c.0;
        let saved = [c.Rbx, c.Rbp, c.Rdi, c.Rsi, c.R12, c.R13, c.R14, c.R15, c.Rip];
        assert_eq!(saved, std::array::from_fn(|n| 0x100 + n as u64), "{offset:#x}");
        assert_eq!(c.Rsp, stack.as_ptr() as u64 + 14 * 8, "{offset:#x}");
    }
}

/// The title's own function, with a made-up table in place of its own (docs/asset-policy.md: the
/// executable is read from where the maintainer has it, or the test says it was left out).
#[test]
fn the_titles_lookup_ends_on_a_missing_key() {
    /// Where the title keeps the table and its size (looked up with key 0x1ffff when it is given
    /// no object, so no other title data is needed).
    const TABLE: usize = 0x876fc50;
    const GROUPS: usize = 0x876fc48;
    const LOOKUP: usize = 0x50eb750;
    const KEY: u32 = 0x1ffff;
    type Lookup = extern "system" fn(u32, *const u8, *mut u8, u32, u32, u32, u32);

    let Some(title) = realtitle::get() else { return };
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let sites = title.build.tint_lookup.as_ref().unwrap();
    // SAFETY: the function's type as read in the executable; it touches the table and the context.
    let lookup: Lookup = unsafe { std::mem::transmute(title.base + LOOKUP) };
    let table: &'static mut [Group] = Box::leak(table(EMPTY).into_boxed_slice());
    let at = table.as_mut_ptr() as usize;
    title.write(TABLE, at);
    title.write(GROUPS, table.len() as u32);
    let look_up = move || {
        ends_in_time(
            move || {
                let mut context = [0u64; 0x100];
                lookup(0, std::ptr::null(), context.as_mut_ptr().cast(), 1, 0, 0, 0);
            },
            move || {
                // Every slot now holds the key, whichever the tag: the lookup finds it and ends.
                for tag in 0..0x80u8 {
                    for group in 0..4 {
                        // SAFETY: the leaked table.
                        unsafe { (at as *mut Group).add(group).write_volatile(Group { tags: [tag; 16], slots: [[KEY, 0]; 16] }) };
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            },
        )
    };
    assert!(look_up().is_none(), "stock: the lookup ended by itself");
    // SAFETY: the mapped executable of this build; none of its code runs now.
    unsafe { install(title.base, sites) }.unwrap();
    let before = MISSING.count.load(Relaxed);
    // SAFETY: the leaked table; no lookup runs.
    unsafe { (at as *mut [Group; 4]).write([FULL, FULL, Group { tags: [EMPTY; 16], ..FULL }, FULL]) };
    assert!(look_up().is_some(), "fixed: the lookup did not end");
    assert_eq!(MISSING.count.load(Relaxed), before + 1);
    assert_eq!(MISSING.key.load(Relaxed), KEY);
}

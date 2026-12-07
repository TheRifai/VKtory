# The title's range-allocator race (boat-load hang)

Code: `crates/victory-loader/src/hooks.rs` (`alloc_lock`, switch `VICTORY_ALLOC_LOCK`). Issue #62. PRs #53 (fix, default
off) and the default-on change after it.

## Current state (2026-12-07)

- **What it is:** the title's range allocator keeps memory pieces in a list linked by 16-bit indexes. The
  function at title+0xbc0380 checks a slot's sizes without the allocator's lock, then frees and allocates its
  ranges, each step taking and dropping the lock. Two workers on one slot both allocate, and the second
  overwrites the first's live node. The list closes into a ring, and the next walk spins forever.
- **What it looks like:** a load that never ends; one title thread runs at 100 % (its CPU time grows between
  two snapshots), every other worker sleeps. Top frame in the range-free walk, title+0xad5200..+0xad524f
  (seen at +0xad5241, +0xad523b), or in the range-alloc walk, title+0x2626860..+0x2626980 (seen at
  +0x2626873, return address +0x82cd46 = right after the one call to +0xbc0380). Both ranges are the same
  fault; hang classifiers should name both "allocator loop".
- **The fix:** the one call to +0xbc0380 (at +0x82cd41) goes to a stub that holds the allocator's own
  recursive lock across the whole function, plus `is_free_node`'s `je` becomes `jbe` (no index from the
  0xffff sentinel up counts as free; this only acts on a list that is already damaged, so it can hide damage).
- **Evidence:** boat loads, same binary, switch off 6 hangs in 200, on 0 in 200 (Fisher two-sided p = 0.03;
  the remaining rate with the fix is below 1.5 % at 95 %). 45-minute city soak with it on: clean. The two
  fixes were always tested together, so the runs do not say which one helped.
- **Only build 1.0.2.1** (hash prefix `b99f876b74d4a77f`). Other builds are left alone, with one warning.

## ABI facts the stub relies on (checked byte by byte, 2026-12-06)

- +0xbc0380 takes three register arguments (rcx, rdx, r8), none on the stack, and returns in rax. The stub
  still saves and restores rcx, rdx, r8, r9 and xmm0-xmm3 around the lock call, so a fourth argument would
  also survive.
- +0x4b40 (take) and +0x4d9dab0 (drop) take the lock object's **address** (title+0x76b8e70) in rcx, not its
  contents. The lock is recursive, so +0xbc0380 taking it again inside is safe; no new lock order appears.
- Windows x64: rsp is 8 mod 16 at entry, so the stub's 0x88-byte frame keeps every call 16-aligned and gives
  each callee its 32-byte shadow space.

## Why the stub has unwind information

A stack walk (crash dump, hang catcher, debugger) from inside +0xbc0380 needs a function-table entry for
every frame on the way up. Code in memory we allocate has none unless we register one
(`RtlAddFunctionTable`). Without it every caller above the stub is lost, which would cut short every
allocator hang or crash dump once the fix is on by default. The entry describes the stub's 7-byte prologue
(`sub rsp, 0x88`, `UWOP_ALLOC_LARGE`); the epilogue (`add rsp, 0x88; ret`) is the form Windows recognises on
its own. Test: `windows_finds_the_stub_unwind_information` (Wine finds the entry).

## Rules learned

- A patch of title code applies **both parts or neither**: check every site's bytes and get every piece of
  memory first, then write. A half-applied fix is a third configuration nobody tested.
- Hooks for the title's executable run only for the executable: a DLL never has its hash, and one the title
  loads later is mapped while title threads run.

# Bugs in the title's own code, and our switches for them

Code: `crates/victory-loader/src/title_fixes.rs` and the files in `title_fixes/`; places and stock bytes:
`crates/victory-sites`. Owner's yes of 2026-12-14 for these four switches and no others, off by default: three for bugs,
one that only counts a wait.

## Current state (2026-12-14)

- **Built and tested on the CPU only.** No game run yet, so nothing here says what a fix does in the game.
- With all four switches off nothing is written, no memory is taken and no thread runs.
- Only build 1.0.2.1 (hash prefix `b99f876b74d4a77f`). Any other build or byte: left out, with one warning.
- Every gate, baseline and speed run has all four off. The log says so on every start, one line per fix.
- Tests on the title's own functions run when `VICTORY_TEST_TITLE_EXE` names the executable (mapped, never started):
  `cargo xwin test -p victory-loader` as in `tools/testcount/counts.toml`. Without it they say they were left out.

## How a fix is put in

- It runs right after the executable is mapped, before any title thread exists, so no thread can be in the code it
  changes. All of a fix's places are compared first; then all are written, or none.
- Nearly every place is a `call rel32`. It goes to a 14-byte jump in memory near the title and from there to a Rust
  function of ours with the same arguments, which calls the title's function itself. A jump needs no unwind
  information: it changes neither the stack nor a register.
- **A jump out of a function looks like its end to a stack walk.** Windows takes a `jmp rel32` that leaves a function
  for a tail call, so a walk from exactly that instruction goes wrong. Code of ours that runs in a title function's
  frame leaves through a register instead (the tint stub does). The jump into that stub has no room for that: a
  walk from exactly there misses the callers. It cannot fault, so only a sampler could stop there.





## Rules

- No fifth fix without the owner's yes for it.
- A fix goes when its removal condition (at its switch's definition) is met.

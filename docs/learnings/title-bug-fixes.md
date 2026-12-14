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

## `VICTORY_TINT_FIX` (0, 1): the lookup that never stops

- **What it is:** the title looks tints up in a table of 16-slot groups with one tag byte a slot (0x80: empty). The
  lookup at title+0x50eb750 goes from group to group and stops only when it finds its key. The three other functions
  that walk the same table (+0x56c6340, +0x4f13a50, +0x554f7e0) also stop at a group with an empty slot. This one was
  left without that test: a missing key spins for ever.
- **What it looks like:** the picture freezes; one render worker runs at 100 % between +0x50eb80f and +0x50eb9d7.
- **The fix:** the step to the next group (+0x50eb9d1) goes to a stub that makes the same test as the other lookups
  (`vpsignb` first, so only 0x80 counts as empty, not a deleted slot). On a miss the function returns: that object
  goes without its tint for one frame.
- **Shown on the title's own function:** a made-up table without the key never ends stock, ends with the fix.
- **Not covered:** a table of size 0 (a crash, not this freeze), and a worker that holds an old table while another
  thread grows it. Whether our layer ever sees a missing key is not known: the count in the log will tell.

## `VICTORY_WEATHER_FIX` (0, 1): the weather schedule that gets stuck

The title looks its weather up in a calendar, at the world clock plus a day offset plus a time offset ("the calendar's
now"). After a forced weather the calendar takes over again. Four mistakes are in the way, each shown on the title's
own functions with a calendar of ours:

1. The release (+0x2371b40) puts the end of the last hold on the plain clock's day; the check (+0x23710a0) uses the
   calendar's now. Day offset above 0: over at once. Below 0: it lasts for days.
2. The release's two looks and the look "in h hours" (+0x2370e40) leave the time offset out; the normal update
   (+0x2370f50) puts it in.
3. The day before day 0 (+0x2370f00) is worked out without a sign: some other day.
4. "Clear the lasting weather" (+0x3eb8510) returns early when none is forced and leaves the lasting flag
   (+0xab461c5) of a running change set.

- **Saves:** the fix writes no offset, date or save format. But the title saves the weather and both offsets it has
  (+0x2880cb0, +0x2880d50), and with the fix these can be others than without. **Back the saves up before the first
  run with it.**
- **Two fixes exist for the hold, and they must never be put together.** This one moves the hold's end to the
  calendar's now; ReVIctory's `weather_fix.rs` takes the offsets out of the check instead.
- **Not covered** (ReVIctory's is): a script that sets a weather as not lasting, and a weather the calendar lacks.

## `VICTORY_RAIN_RANGE` (0, count, fix): the rain map's height range

- **What it is:** the rain's height map is drawn from a copy of its view (+0x200e0ce copies 0x730 bytes to the rain
  object +0x7c0). The map's height range is at +0xf50 and +0xf54 of the same object, outside the copy, and the build
  of the map (+0x359ded0) reads it from the object later. When the rain's update (+0xe4b120) writes in between, one
  frame's heights are read with another frame's range.
- **Seen in the code; not yet seen to happen with our layer.** `count` is for that: it changes nothing the title reads.
- **`fix`** gives the build the range that was saved in the same call that copied the view.
- **Rule before `fix` is used:** a `count` run in rain with ranges that differ, at least 1,000 copies closed with their
  draws and then their build, and **0 split** (built before its draws, or only one of the two). The title keeps one
  copy, so a copy between one frame's draws and its build would make the saved range the wrong one. Each copy gets a
  number and is judged when the next one closes it. The last copy of a run proves nothing and is printed apart: judge by
  the last line in which it is drawn and built, or neither, and the very last line must say 0 split too.

## `VICTORY_FRAME_BLOCKS` (0, count): the blocks of view descriptors a frame is recorded with

- **What it is:** the title makes 32 blocks of 256 KB for its recording threads, once at the start (the 32 is in
  +0x5c5ff00, at +0x5c5ff4a). Two twin functions take one (+0x49b0, +0x31b90). A thread waits when its share is used
  up (+0x37a50), or, when no block is free, in steps of one millisecond.
- **No claim about speed.** Whether any thread waits with our layer is not known. `count` counts the blocks taken and
  times both waits.
- **96 blocks would stop the renderer today, so there is no switch for it.** The blocks are the last part of the
  title's view heap (+0x5c5ff00 sizes it, +0x5cabb00 makes it). 32 blocks of 256 KB at 32 bytes a slot are 262,144 of
  its 1,245,184 slots; 96 make it 1,769,472. vkback's `HEAP_SLOTS` is exactly 1,245,184: it refuses to make a bigger
  heap, and shaders read a slot past it as null. If `count` shows a wait worth removing, the order is: more slots in
  vkback and the translator (a new `TRANSLATOR_VERSION`, so every shader is translated anew), then the 96.
- **Not counted:** the wait for the lock of the list (+0x5c280), the work just before a wait (+0x2474f70, +0x581ce20),
  and a submission's wait for a free place in the queue (+0x2a42d0: it takes one from a counter at +0x75e5ed8, then
  gives the blocks back through +0x24749d0). More blocks would not shorten any of them.

## Rules

- No fifth fix without the owner's yes for it.
- A fix goes when its removal condition (at its switch's definition) is met.

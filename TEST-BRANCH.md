# test-next: a branch for testers

New patches that are not in main yet. This branch is never merged into main and never rewritten. Each head given to a
tester has a tag (`test-20261214a`, then `b`, ...). A result counts only with the commit or the tag.

Based on main 16c82e7. For a comparison with main, build that commit.

## What is in it

| Part | Switch | Here |
|---|---|---|
| Memory leak, first part | `VICTORY_VIEW_CLEAN=0` turns it off | on |
| Heap sync remembers what it sent (PR 124, first part of the sun fix) | none | on |
| Switches for faults in the title's own code (PR 122) | `VICTORY_TINT_FIX`, `VICTORY_WEATHER_FIX`, `VICTORY_RAIN_RANGE`, `VICTORY_FRAME_BLOCKS` | off |

**Please do not turn the PR 122 switches on yet.** They patch the title's code in memory, and our own first run with them
has not happened. We say so when it has.

## State of the leak fix

- It zeroes words of a view's description that mean nothing, before the view is stored. It writes no file and no save.
- In our runs the table of view shapes held 77,796 entries after 30 minutes instead of 1,858,112.
- It does not end the leak: the table still grows, only much slower.
- Not finished: a 2-hour run, a long drive and the speed comparison.
- Known risk: a texture can stay missing when the title empties its slot and later writes the same texture back
  (issue #128). Main has this fault too; the fix makes it more likely. One empty slot in our runs has no explanation yet.
- The leak fix and PR 124 first ran together on this branch: one 190 s city run, no fault.
- Speed with the leak fix is not settled in the city. Our timed runs found no slowdown in the prison. In the city, fps and
  the slowest frames did not move, but frames just over 35 ms and renderer time leaned slightly against the fix. If you
  compare speed, run the same build with and without `VICTORY_VIEW_CLEAN=0` and report both.
- PR 124 spends up to 0.34 ms a frame on the submitting thread. That work moves to other threads in a later version.

## Before the first run

1. Copy the title's save folder (`tools/save.sh backup <name>`), and start each test from a stored save.
2. Stop a run when the free RAM (`MemAvailable`) falls under 2 GB, and write that in the report.

## Tests, in this order

Change one thing at a time.

1. **Start check, no input:** stand in the city for 5 minutes, once as the branch is, once with `VICTORY_VIEW_CLEAN=0`.
2. **A 45-minute drive through the city**, as the branch is. Memory record every 10 s.
3. **The same route and length with `VICTORY_VIEW_CLEAN=0`.** Tests 2 and 3 show how memory grows with and without the fix.
4. **The same drive on main 16c82e7**, only if test 3 shows a fault you have not seen before.

## Which part is it?

- The fault goes away with `VICTORY_VIEW_CLEAN=0`: the leak fix.
- It stays, and main 16c82e7 does not have it: PR 124.
- Main has it too: an old fault. Still worth a line.

## What a report needs

- the commit or tag, and every variable that was set
- the save or scene and the length of the run
- resolution, desktop or headless, and other programs that were open
- Mesa and kernel version
- the memory record: the title's resident memory, `MemAvailable`, GTT and VRAM use, with the card's total use at the
  start and at its highest
- device loss, hang or crash: yes or no, with the log lines
- F9 marks or pictures with their times, and what the player saw in their own words
- `vk.log` and `loud.txt`

Results from another PC stand beside our own tests. They do not replace them.

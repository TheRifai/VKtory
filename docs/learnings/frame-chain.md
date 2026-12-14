# The frame chain: which thread does what, in what order (2026-12-03)

One page for the standalone Vulkan path (vkback live): the threads a frame passes through, the order of a
frame's steps with their measured cost, where that order differs from the console's, and why the steps do
not overlap more. Written from the code at 2ae0319 and the learnings named at each number; nothing was run
for it. Read it before any change to timing or ordering (two partial redesigns, at the end, moved fps by
about 0.2 and broke ordering).

## Current state

- A frame is a **serial chain**, not one busy thread: the title records, our heap sync runs on its
  submitting thread, the events are handed over, decoded, replayed by the renderer, submitted, run by the
  GPU, and the fence goes back to the title, which waits for some fences inside the frame. *Solid*
  (cpu-perf-1.md, three times: cutting one thread alone did not raise fps).
- In the prison cell the GPU (~35 ms) and the renderer (~33-34 ms on CPU) are each near 33.3 ms, and the
  frame is 43-45 ms: about 8-9 ms a frame is chain, where neither is busy (prison30.md; TASKS "The serial
  frame chain").
- These prison figures are prison30's (2026-11-29, the settled cell: the last 240-300 presents) and were
  not measured again for this page. Controlled runs on 2ae0319 (2026-12-04, PR #2's gate, main arms, world
  0-140 s, two runs each): prison mean 37.1-37.4 ms with GPU busy 26.0-26.3; city with scripted turns mean
  40.0-41.1 ms with GPU busy 27.8-28.5. The windows differ, so the cell's 8-9 ms gap is not re-measured on
  main.
- Biggest differences from the console: (1) the console's GPU runs what the title recorded; here every
  list is replayed on the renderer after the Execute, so recording happens twice and the second time is on
  the chain; (2) descriptor slots need a CPU step (heap sync, index slots) between the title's write and the
  GPU's read; (3) all of the title's queues run on one Vulkan queue in submission order; (4) a present runs
  whatever every queue holds (`release(true)`).
- **Measurement pitfall:** the run report's `title:heap-sync` class (greenfield/tools/frec/frames.py,
  `classify`) puts a frame in this class when title wait is its largest share and the sync is 30 % of that
  wait or more; the report then counts the frame's whole time above 33.3 ms under the class. The sync's own
  time in those frames is about half the class's ms (city 7,295 of 15,870; boat 5,995 of 13,002).
- **The event hand-over must send what is queued even with an empty buffer** (2026-12-14, #119): a thread moves
  `BUF` into `TAKEN` and only then sends it under `SENDING`. In between, `BUF` is empty while other threads' events
  wait in `TAKEN` or are on their way, and a `flush` (the present's FRAME marker) that found `BUF` empty returned
  before they were with the unix side. An empty buffer does not mean everything is sent. *Solid* (test `a_flush_sends_the_batch_another_thread_just_took`, red before the
  fix).

## The threads

The threads a settled frame passes through on this machine (8 logical CPUs; what each costs is in
cpu-perf-1's table). "PE" is our Windows-side code (victory-gpu in `victory.exe`); "unix" is the vkback library
in the same process (vkback-unix).

| thread | side | what it does | waits on | what waits on it |
|---|---|---|---|---|
| title submitting thread | title + PE | calls ExecuteCommandLists, Signal, Wait, Present; in Execute runs our heap sync (`queue::execute` -> `descriptor::sync_heaps`), then the event hand-over (`vklive::hand_over`) | heap-sync pool; the event buffer's lock and the unix call returning; fences it polls (the title's own pacing) | the renderer (no work until the Execute's batch arrives) |
| title list workers (5) | title + PE | record lists; each call becomes an event (`record::call!`, slot reads go with it as one `SLOTS` unit); events go to the unix side every 256 KiB | event buffer lock (`BUF`, `SENDING`) | the submitting thread (its Execute names their lists) |
| `victory-records` pool (the caller plus 1 helper on 8 logical CPUs, plus 3 on 16: `cores::scaled(6, 1)`) | PE | heap sync's page jobs: read changed heap pages, compare, make the loose slot list (`spread::each_view`) | pages to read | the submitting thread (in Execute) |
| `vkback-remaps` | PE | maps deferred page remaps once the renderer releases them (victory-gpu `maporder.rs`) | release from the submission thread | renderer at a present (`maporder::wait_done`); title remap threads (holdfrees branch only) |
| `vkback-fences` (PE) | PE | takes fences the GPU reached from the unix side, sets them and their events (`vklive::start_watcher`) | unix watcher | the title's fence polls |
| `vkback-decode` | unix | list stage: sorts list calls into per-list recordings, pairs each Execute with its slots and closed lists (`live/liststage.rs`) | title batches | renderer |
| `vkback-live` (renderer) | unix | per Execute: index slots (`slot_reads`), slot retries, texture refresh, `run_list` (pipelines, draw recording, in-list slot reads), held queues, Signal/Wait, Present | decoded batches; at a present, the remapper | submission thread, descriptor helper, recording threads |
| `vkback-desc` | unix | descriptor bytes made aside (`descjob.rs`): an Execute's index-slot jobs run while the renderer records its lists | renderer's hand-off | submission thread (`Ticket`) |
| `vkback-rec0..2` | unix | replay taped command buffers into Vulkan (`tape.rs`) | renderer's tapes | submission thread |
| `vkback-submit` | unix | in queue order: umem bind flush, waits for the helper's round and the tapes, `vkQueueSubmit`, the present's blit and `vkQueuePresent`, remap releases (`submit.rs`) | `vkback-desc`, `vkback-rec*`, umem binds | GPU; remapper (releases) |
| `umem-binds` | unix | sparse binds for remaps beside the submission thread | | submission thread (`bind_wait`) |
| `vkback-fences` (unix) | unix | waits on the timeline semaphore, hands reached fences and timestamps to the PE watcher (`watcher`) | GPU | PE fence watcher |
| GPU | | runs one Vulkan queue in submission order | submissions | timeline watcher |

Helpers off the chain, among them: `vkback-shown` (present-wait trace), `vkback-arena`,
`vkback-containers`, `vkback-pcache`, `vkback-log`, `vkback-triggers`, and the screenshot threads
(`vkback-shotreq`, `vkback-shot`, `vkback-shotio`).

## One frame, in order

Costs are ms a frame (a present) unless marked. "Prison" = the settled cell, "city" = the city play session
20261203-222041 (build 116a4a3, uncontrolled: the user moved and recorded), "boat" = boat run A1 of the
hair-pr2 ABBA (build d9fd712, world 0-140 s). A dash means no learning or run gives the number.

| # | step | thread | cost | source |
|---|---|---|---|---|
| 1 | The title records the frame's lists; every call and the slots it reads become events, sent every 256 KiB | 5 title workers | ~23 ms each (40 % of a core), 17 % of it in ntdll | cpu-perf-1 prof0 |
| 2 | **Heap sync** before each Execute: ask which heap pages changed, read and compare them, queue the changed slots as one `SLOTS` event ahead of the Execute | submitting thread + `victory-records` | city 5.8 mean, 4.4 p50, 12.6 p90, 34.5 p99; boat 7.7 mean, 6.4 p50, 12.1 p90 (frec `hsyncus`); 14-21 Executes a frame. Was 31-33 (cpu-perf-1), 11.9 (prison30), ~5.6 after #127 (TASKS) | city/boat lat.txt (`hsyncus` on the frame lines) |
| 3 | The batch is handed to the unix side (copied there) | submitting thread | ~0.3; Execute returns once its batch is there | cpu-perf-1 "ruled out" |
| 4 | List stage decodes the batch; a frame's first batch is 3-7 MB with the Execute at its end | `vkback-decode` | 4-6 for that batch (in pieces since c711ee35) | cpu-perf-1 chain table |
| 5 | Renderer, per Execute: index slots, then retries | renderer | prison 12.7-13.2; city 6.9 in frames over the line (25,276 ms / 3,665) | prison30; city report labels |
| 6 | Texture refresh (refills of watched textures) | renderer (+ GPU fills) | prison 1.5-4.6 (+1.0-1.3 GPU); city "tex: refresh dirty" 4.28 + "gpu: texture fills" 2.21 (GPU time), a present over all 4,696 | cpu-perf-1; city vk.log profile lines |
| 7 | `run_list`: draw recording, in-list slot reads, state | renderer | prison ~16 (recording 7.5, slot reads 3.5) | prison30 |
| 8 | Descriptor bytes for step 5 made aside | `vkback-desc` | 10.8-11.2 (not on the renderer) | cpu-perf-1 |
| 9 | Submission: bind flush, wait for helper and tapes, `vkQueueSubmit` | `vkback-submit` | 0.37 per submit (64 MiB chunks), 4.7-5.2 a present; descriptor wait 2.8 | cpu-perf-1 |
| 10 | The title's early one-list Executes: it waits for each one's fence before sending more | title, through 2-9 | 3.4-8 each, 2-3 a frame | cpu-perf-1 chain table |
| 11 | The many-list Executes, back to back | renderer | 28-34 (prison, before prison30's cuts) | cpu-perf-1 |
| 12 | GPU runs the frame; starts late and overlaps the next frame by ~20 ms | GPU | prison 35 busy, idle 7.9 (recording 2.7, handed over 1.7, not begun 2.8); city 22.7 mean; boat 29.8 | prison30; reports |
| 13 | Fence reached -> handed to the title | `vkback-fences` x2 | 0.01 | vkback-live-cpu latency chain |
| 14 | Present: `release(true)` runs every held queue, waits for every released remap; blit and `vkQueuePresent` go to the submission thread | renderer, then `vkback-submit` | city: "present waits for the remapper" 9,631 ms in 676 slow frames; remap reached->released p99 33 ms, taken->done p99 30 ms | city report |
| 15 | Next frame: the title's first batch arrives 2-16 ms after its Present was handled | title | renderer idle 7-10 waiting for it | cpu-perf-1 |

Per frame on average: city renderer busy 25.7, title wait 18.3, GPU 22.7 (frame 47.2); boat 27.2, 12.9,
29.8 (frame 45.4). "Title wait" is renderer idle waiting for the title's next batch, which includes step 2.

## Where it differs from the console

What the console does is taken from the code's own statements (maporder.rs, live.rs comments, TASKS items
named); none of it was measured on a console here. Rows marked *Inferred* rest on victory-gpu's rules or
the D3D12.X model, not on a console statement in the code (the `release(true)` comment states victory-gpu's
rule).

| step | console | here | cost of the difference |
|---|---|---|---|
| recording | the title's list calls write GPU commands; Execute hands them to a hardware queue | calls become events; the renderer replays them after the Execute (steps 4, 5, 7, 11) | the replay is on the chain: the renderer's work on a frame (step 11: 28-34 ms in the prison before prison30's cuts) starts only after each Execute |
| descriptors | a slot is memory the GPU reads when a shader runs; no CPU step | a slot holds our tag record; heap sync finds changed slots (2), the renderer turns them into Vulkan descriptors (5, 8); in-list slots are read at record time (TASKS "Descriptors read at record time") | step 2 on the title's thread, step 5 on the renderer |
| queues (*Inferred*) | graphics, compute and copy queues run side by side; waits order them on the GPU | one Vulkan queue, submission order; a queue's waits hold its work on the renderer (`held`, `cut_parts`) | no async compute overlap; held work waits for the renderer to release it |
| present (*Inferred*) | does not flush other queues or break their waits | `release(true)`: every held part runs, every held wait is passed, every released remap is waited for (TASKS "A present runs what every queue holds") | city 9.6 s of slow-frame time; the title is kept within about one present |
| page remaps | a page-table update in the queue's order | ordered the same way, but done by a CPU thread with sparse binds after earlier submissions (maporder.rs) | remap p99 ~30 ms per step; presents wait |
| frees, object ids (*Inferred*) | the title frees after its fences; GPU work holds addresses, not objects | objects keyed by the title's id, destroyed at the GONE event; held work may see a reused id (TASKS "Held work can name an object whose id the title already reused") | correctness risk; blocks keeping held work across a present |
| fences | GPU writes them | renderer -> timeline -> two watcher threads (13) | 0.01 ms, not a cost |

## Where work could overlap, and why it does not today

1. **Heap sync while the title records.** It runs inside Execute because its slots must be in the stream
   ahead of that Execute and must be the latest words. Earlier rounds would be as faithful (the console's
   GPU reads slots even later, at execution) but are not built for the standalone path: the early rounds
   and aside thread (`begin_sync_heaps`, `VICTORY_HEAP_SYNC_EARLY`) existed only on the D3D12 path, which is
   not in this tree (named in the descjob.rs header); there is no code to reuse.
2. **Index slots written as they arrive.** The renderer writes an Execute's index slots only when it reaches
   that Execute (step 5), because they come packed in front of it. With early sync rounds they could be
   written when they arrive (cpu-perf-1 "Next" 3, still open).
3. **The GPU starting sooner.** A frame's first submissions carry almost no GPU work; the GPU's burst begins
   ~25-30 ms into the renderer's frame (cpu-perf-1). Nothing overlaps there because steps 2-7 are serial for
   each Execute.
4. **Decode while the title records.** Done in part: events go every 256 KiB (c711ee35), but the Execute's
   own batch is still decoded after it arrives.
5. **Other queues across a present.** Blocked by `release(true)`; the attempt to lift it is below.
6. **Title remaps while held work is pending.** Blocked by object-id reuse and frees not being held in stream
   order; the attempt is below.
7. **Async compute.** One Vulkan queue; not tried.

Why cutting one link has not paid: the chain is a loop through the title's fence waits (step 10). A faster
link moves the wait elsewhere, and a faster title also bought more texture refills (cpu-perf-1 "The refill
loop": frames got slower until the write-combined heaps moved to VRAM, prison30). Measure the whole chain
(`VKB_LAT`, frames.py, `gpuidle.py`) for any change here.

## The two past attempts

| branch | what it changed | what it gained | what it broke |
|---|---|---|---|
| `greenfield/presentwait` (parked 2026-12-01) | a present runs only its own queue's held work and what it depends on (`present_needs`); remaps waited for only when the frame depends on the queue | renderer blocked at presents 9.3-10.5 s per boat run -> 0; long frames 712 -> 581; fps +0.2 | new loud kind "root view over memory that is not committed" (70 hits, house validation run). *Inferred:* the present flush was also a brake; without it the title ran ahead and freed memory that held streaming work still named |
| `greenfield/holdfrees` b340e1f94 | title frees and remaps take a stream position and wait for a watermark of recorded work | 0 of the new loud kind; boat p99 134/127 -> 121/113 ms | the title's remap threads waited 42 s per run (2,400 waits, longest 0.5 s); title:io in long frames 0.8/1.7 -> 6.4/5.1 s; a prison load ran late; "object id made again while held work may name the old object" 19 times |

Source: TASKS "A present runs what every queue holds", "Title page remaps wait for renderer lag
(holdfrees settle)". The lesson both share: ordering rules here are also pacing. Removing one (the present
flush) lets the title run ahead into a race; replacing it with a wait moves the wait onto the title. Change
one rule at a time, with a validation run and a chain measurement each.

# Roadmap

The whole project on one page: the goal, where things stand, what is done, what is missing, and the order of
work. Details live in `docs/TASKS.md` (one entry per item, with evidence) and `docs/learnings/`. This file only
links to them. Update it when a phase changes, not for every item.

*Draft, 2026-12-03 (continuation fork, `TheRifai/VKtory` on disroot).*

## The goal

VKtory runs an Xbox Series title on Linux through Wine and its own Vulkan renderer (`vkback`). The project is done
when the game plays **at console parity or better**, meaning all four of these hold:

1. **Speed.** A stable 30 fps or better through the whole game: every frame at or under **33.3 ms** with warm
   shader caches, including the most demanding places. The city and the prison are full of people, and crowds
   are what pull the frame rate down most. Frames that compile new shaders are reported separately and kept rare.
2. **Picture.** The image matches the console: lighting, shadows, hair, ray-traced indirect light, LOD fades. Check
   against console footage and the picture gate.
3. **Stability.** Long sessions without crashes, device loss, black world or memory growth.
4. **Reach.** The same on the reference card (RX 9070 XT, RADV) first, then smaller cards (8 GB), other drivers
   and the Series S version.

## Where it stands (2026-12-04)

| Area | State |
|---|---|
| Speed, city run (`city70`, scripted turns) | mean 40.0-41.1 ms (24.4-25.0 fps), p99 70-81 ms, 83-85 % of frames over 33.3 ms. Controlled A/B/B/A main arms, 140 world s, warm store, BCPack tables (2026-12-04, on 2ae0319). |
| Speed, prison cell (`prison`) | mean 37.1-37.4 ms (26.7-26.9 fps), p99 122-132 ms, 56-57 % of frames over 33.3 ms. Controlled A/B/B/A main arms, 140 world s (2026-12-04, on 2ae0319). |
| Speed, boat start with its cutscenes | about 22 fps, mean 45 ms, about 86 % of frames over 33.3 ms (2026-12-03, T6). |
| Speed, house (`rt1`-`rt3`) | about 17-19 fps when the view takes in the city. Used mainly as the validation and picture scene. |
| Where a heavy frame goes | City70 in play: the renderer is busy about 29 ms and the GPU about 29 ms, but they overlap for only about 18 ms, so the frame is about 42 ms. About 13 ms is lost because the work runs in turn. The prison is different: three frames in four are at the title's own 33.3 ms pace, and the mean (37.5 ms) comes from spikes. With full overlap the floor is about 29 ms (city) and 26 ms (prison). The city GPU has little margin: its steady load at p90 is about 33 ms. |
| Test hardware | Every run used this machine's GPU overclock. A stock baseline is due when the owner is back. |
| Picture | Most scenes render correctly: prison RT light, boat and cutscenes, faces, glass, video. Hair flicker fixed by PR #2 (merged 2026-12-04). Open: headlights, LOD cross-fades, a shadow flicker in a boat cutscene, long-session black world. |
| Validation | One known Vulkan validation error left (`06409`, the 128 GiB buffer); the three descriptor-limit errors are gone since the two-family layout merged. |
| Stability | 45-minute sessions without a crash; a rare title crash and a rare device loss remain open. Host memory grows without end: standing in the city, the title's RAM went from 4.2 to 11.1 GiB in 101 minutes on a second RX 9070 XT PC, and a 45-minute drive left 1.4 GiB free (2026-12-09). The lead is the descriptor view tables (issue #49; PR #113 adds counters). GTT arena blocks are a second, separate growth. |

## Done so far (milestones)

- **One renderer.** `vkback` talks to Vulkan directly; the old D3D12 path is removed (victory-gpu went from 107.6k
  to 21.1k lines). The old path ran the same world at 62-68 ms a frame, and today's is about 43-47 ms.
- **The console's memory model on a PC GPU.** One flat window over title memory (GPU reads at title address +
  constant). The title's write-combined heaps live in VRAM. Textures spill to GTT (system memory the GPU can reach)
  instead of being refused when VRAM is full. An age sweep gives idle GTT copies back: about 1.04 GB down to about
  805 MB over 15 minutes. That change is tested and awaiting merge.
- **Descriptors.** The descriptor heap is batched for sync (prison 18-19 to 22-23 fps), and laid out as two mutable
  descriptor families (validation clean, no speed cost).
- **Shaders.** The DXIL to SPIR-V translation runs through dxil-spirv, with a shader store (one SQLite database per
  translator version) so warm runs translate almost nothing. Shader fixes include helper lanes for glass, wave-wide
  distant-shadow walkers, and indirect mesh dispatches.
- **Streaming.** Image arena blocks are made ahead on their own thread (boat 20.9 to 23.1 fps, p99 194 to 164 ms).
  Partial texture fills read mapped pages.
- **Engineering.** CI on Linux (build, clippy with warnings as errors, native tests). Lint tables are kept in step.
  Loud-fail counters make every known-wrong path visible. The frame flight recorder (`frames.py`) does per-frame
  analysis. Async screenshots.
- **Process (continuation fork).** PRs are judged by A/B/B/A runs plus validation and a picture check, every test
  run is logged, and repo activity is watched. A standard benchmark tool (`tools/bench`) is being built.

## What is missing

Grouped by track. The **speed track comes first**: the other tracks feed it (a wrong picture or an unstable run
makes speed numbers meaningless) or come after it.

### 1. Speed: renderer CPU (TASKS "Performance")
- Index slot reads at Execute. The title rewrites these descriptor slots every frame, so caching does not help (issue #3). The remaining cost is churn and the write path.
- Draw and dispatch recording, list execution, the serial frame chain: work that could overlap but runs one after another.
- Scaling with crowds: the city and prison cost more because of the number of characters. Measure how renderer time grows with draw count.

### 2. Speed: GPU time
- Ray tracing and GI compute (the biggest single dispatches). Next: an offline ACO census of the heavy shaders, then pipeline robustness on the 14 shaders that need it (`learnings/gpu-time.md`).
- Overhead that the console does not have: depth-twin copies, texture refills, clamp prologues.
- Memory placement: VRAM vs GTT for hot resources. Hardware BVH node tests.
- Barriers: closed, measured no gain (a read-only skip saves 0.1 %; the 4.8 ms sync class is mostly profiler overhead).

### 3. Speed: spikes and stutter (the p99, not the mean)
- Page remaps during streaming (presents waiting up to about 200 ms), placed image creation in the streaming phase, seconds-long title stalls. (The texture refill loop moved to Phase 1: it is also the largest streaming cost per present.)
- Present pacing: VRR full screen (in review), pacing without VRR, native Wayland.

### 4. Picture parity (TASKS "Parity and correctness")
- Hair brightness flicker: fixed by PR #2 (depth twins, merged 2026-12-04).
- Headlights cast no light. LOD cross-fades ignore the per-pixel sample mask.
- A shadow flicker on a character in a boat cutscene. Clothing drawn see-through after long sessions.
- Ray tracing and GI parity in all scenes, not only the prison cell.
- Texture pops at fast turns and camera cuts; TV video blocks after a cut; one teal head (play issues P2, P7, P4).

### 5. Stability
- Issue 17 (city TCP device loss): fix merged, PR #89 (4610e8e). Out-of-range view indices now read each family's null reserve slot. On our RX 9070 XT: the out-of-range read was counted in 5 of 9 diagnostic city runs; no TCP fault in 21 city runs on the fix (20-run bar met 2026-12-08); main lost the device once in 6 city runs in the same sessions. A second RX 9070 XT PC ran 20 city soak runs on 4610e8e without a loss (corroboration only: no pre-fix control there, build and kernel log not verified by us). F1b (Series S profile, 64-byte descriptors forced, 2026-12-08): no TCP or GPUVM fault; the boat start ran to present 6,480 and then hit the separate Series S gfx ring timeout (#48), and the prison ran its full 6 minutes. The reporter has been asked to test the fix (2026-12-08). Open: a run on real RDNA2; the reporter's answer. Issue 17 stays open.
- A rare device loss on a command-buffer page, the title crash in the upload-chunk node list, the title exiting with code 1, one-draw frames after a cutscene.
- Long sessions: black world, VRAM headroom, and two separate memory growths. Host RAM: the descriptor view tables never free a shape or an entry (issue #49); the root cause is open. GTT: texture arena blocks go to system memory once VRAM is full and do not shrink, also when standing still; the age sweep returns idle GTT copies, and whether it helps here is not measured.

### 6. Translator and architecture
- The planned direct SPIR-V translator. Loop limits without silent cuts. Wave-wide regions.
- Cleanups: one translation, one texture entry, one tiling/format table, no game-specific code, slimmer crates.

### 7. Reach
- 8 GB cards (refill thrash), Series S parity (black cutscenes, one GPU hang).
- Other drivers: a device loss on an RTX 5090 from constant reads, and the `vkGetDescriptorEXT` size rule (VUID 08125) that only RADV tolerates today.

### 8. Tooling and process
- `tools/bench`: one command that runs the reference scenes with scripted input, A/B/B/A against main, and a report that names what failed.
- Timed input from world entry (`WORLD_AT` in tools/play.sh, in review), so scripted runs need no second process.
- Recorded walk scripts through the city and the prison, so moving through crowds is measured too, not only standing.
- On-card GPU tests in CI, or a nightly bench on the reference card. The picture gate as part of every PR check.

## Order of work

**Phase 0: a trustworthy baseline (now).**
- Finish `tools/bench`.
- City (scripted turns) and prison baselines on main: recorded 2026-12-04 (see above). The boat baseline is still due. The boat run first needs an input that stops the title's idle camera: it filmed about 85 % of the window in a different order each run (2026-12-09), so earlier boat comparisons are weak evidence.
- Rebase and re-gate the GTT age sweep.

Exit: every PR can be judged with one command, and the baseline numbers are recorded.

**Phase 1: the biggest frame-time wins.**
One change per PR, each proven by A/B/B/A in the city (scripted turns), the prison and the boat. In order:
1. Memory growth, because it ends a play session. First the view tables: merge the #113 counters as a diagnostic, find the word that still differs between shapes, and fix that at the root; then decide whether shapes and entries must be freed. A cap is not the fix. Done when a 2-hour standing city run and a 45-minute drive show the title's RAM level after load. Then the GTT arena growth, as its own item.
2. Picture fixes in flight: texture pops (`VKB_HOLD_DIRECT`; hold-old is closed), LOD cross-fade mask.
3. The frame chain in the city. Step 1: measure which link the frame waits for (three delay probes, the title's fence waits, list close times, queue ids). Step 2, if step 1 allows: send a big Execute to the GPU in pieces. Step 3, if step 1 allows: write index slots early; then translate lists before their Execute or on several threads, after a design review. Presentwait stays parked. Inputs from the fork research, each read in the source by the implementing session first: late-submission stages for step 2 (digest T35), and a count of unchanged tables bound again within one frame before step 3 (digest T01; issue #3 covers rewrites between frames only).
4. Spikes (the prison and every p99): sparse-bind step 0, then the always-bound memory window, then a bounded bind wait if still needed.
5. The texture refill loop: counts first (jobs 39, 40), then one exact bound.
6. GPU time: measure again first (DIAG-0), then the ranked cuts of `research/gpu-overhead` (refills, native indirect count, walker translation). Closed and not to be redone: barriers, DCC/L2, compute wave size, clamp batching alone. A per-pool placement profile (digest T20) is an input to the memory-placement work. No fork figure counts as a saving here until an A/B/B/A in the city and the prison shows it.
7. The title's side: guard lock D-a (gate queued), D-b on paper. They move up only if the title-thread probe says so.
8. Later or parked: GTT age sweep (rebase first), Goal J count, owner-gated system tests (sched_ext, SMT, stock clocks, an L3 split for renderer threads, issue #34).

Exit: the mean frame time in the city and the prison is under 33.3 ms.

**Phase 2: every frame under the line.**
- Track 3 (spikes, stalls, streaming, pacing), with walk scripts through crowds.

Exit: p99 under 33.3 ms in all reference scenes, warm caches.

**Phase 3: parity and long sessions.**
- Tracks 4 and 5: picture issues and the rest of long-session stability, with 60-minute runs in the bench. (Memory growth moved to Phase 1, item 1.)

**Phase 4: reach and structure.**
- Track 7 (8 GB cards, Series S, other drivers) and track 6 (translator, cleanups). Some cleanups can land earlier when they make a speed change simpler.

Picture and stability bugs that block measurement (wrong lighting, crashes in a reference scene) or that end a play
session (memory that grows until RAM is full) jump the queue in any phase.

## How work is judged

- **Speed:** interleaved A/B/B/A runs with warm caches in the city and the prison, plus the boat scene for streaming and memory changes. Repeat when the difference is under 5 %, because run-to-run spread is about 20 %. Report mean, p50, p90, p99, max, % of frames over 33.3 ms, renderer busy and GPU busy. A win in one scene that loses in another beyond noise is not a win. Each timed run records the quiet-gate hold, the memory available, the swap in use and the swappiness at its start. A run without that record, or one that was disturbed, is run again, not judged.
- **Correctness:** a validation run with no new VUIDs and no new loud-fail kinds, plus a 60-frame burst with correct lighting (house, mean luma 72-78, under 0.4 % clipped). The picture gate for visual changes.
- **Evidence in the PR:** the bench summary, the commits measured, and the reference card and driver.

## Open questions

- Which walk routes through the city and the prison represent "the demanding parts"? They should be recorded once and kept fixed.
- Is a minimum target set for 8 GB cards and for the Series S version, or is the reference card the only target for now?
- Should a nightly bench run on the reference card post its summary to the repo, for example as an issue comment?

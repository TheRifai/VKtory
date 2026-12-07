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
| Stability | 45-minute sessions without a crash; a rare title crash and a rare device loss remain open. |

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
- A rare device loss on a command-buffer page, the title crash in the upload-chunk node list, the title exiting with code 1, one-draw frames after a cutscene.
- Long sessions: black world, VRAM headroom, GTT growth. The fix for GTT growth is ready.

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

Set 2026-12-06 with the owner: fix first, measure only to decide. Work is ranked by what a player feels: hitches first,
then frame pacing, then the average frame rate. A diagnostic runs only when it settles a named decision. Every change
lands behind a switch (default off until its gate passes); a fresh build of main plus passed switches is kept for the
owner. Picture and stability bugs that block measurement still jump the queue.

**Phase 0: one benchmark, run every night (first, days not weeks).**
- Scripted routes, run by a plain script (no person or agent watching each run): a city drive (city70), the prison, the camp
  gunfight, a boat load. Per route: p99 frame time, frames over 33.3 ms, hitches over 100 ms, then the mean.
- A plain-script A/B/B/A runner that reports made and shown fps and the spread between the two control runs (E_ctrl):
  a difference no larger than E_ctrl is not a claim. This is the Phase 0 exit item; `tools/bench` comes after it.
- Shader store clean-up (`vk-store gc`): the store grows with every translator version.
- A nightly run of the latest build against the day before, with one results table. Speed claims still use A/B/B/A in
  the city and the prison (and the boat for streaming or memory changes), batched where possible.
- A frame budget per heavy scene: one GPU profiler capture (RGP) and one CPU profiler capture (Tracy) each, split into
  title logic, our translation and submit, GPU passes and waiting. The three biggest costs are the work list.
- Phase 0 does not hold up M1 item 2: the owner's play session (2026-12-05) already names pipeline builds as the cause
  of every stall over 1 s. Gate shots are taken at the native 3840x2160 window (the 1280x720 window of 2026-12-06 made
  picture checks blind).

Exit: every change can be judged with one command, and the frame budget names the top three costs.

**Phase 1, M1 "no hitches": zero freezes over 100 ms on the benchmark routes with a warm cache; a first (cold) run is
counted apart and has none over 250 ms after the warm-up.**
1. The always-bound memory window: finished and measured work, merged after its final review.
2. Shader and pipeline compiles never happen during play, in stages: (A) start a low-priority build for every
   pipeline the title creates; (B) hold at the menu until the builds are done; (C) translate every stored shader
   offline; (D) prove it with the driver's own counter (no pipeline compiled after world entry). A pipeline-library
   fallback only if (D) fails. The cache is kept across runs, with its size limit set and logged.
3. Frame pacing: no frame is made that is not shown (5 % in scripted runs, up to 14 % in a play session with a screen recorder on the same card). Size it
   first with a counter per skip reason, then a ring of blit resources; a present thread only if skips remain. Then
   even delivery at 60 Hz without VRR. Presentwait stays parked unless the frame budget says otherwise.
4. Streaming hitches: sparse-bind step 0, the texture refill loop, then the memory model (M2 item 1).

M1 and M2 overlap: M2 item 1 starts as soon as its research is in. The exit bars are strict, the order is not.

**Phase 2, M2 "steady 30" on every benchmark route (exit below).**
1. The memory model: emulate less where the title does not depend on it, behind switches: plain memory in place of
   the console's page swaps where it is safe. For the Series S hang (#48): record the writes the watch may miss and
   run it once on that console version, with a time limit.
2. Cheaper descriptor-table mirroring (the heap is rewritten heavily every frame).
3. The hottest shaders: replace the top 20 by GPU time with hand-written versions (written from our own understanding
   of the pass; the asset-policy question is decided first). Only if the frame budget shows GPU passes among
   the top three costs in the city or the prison.
4. The frame chain in the city, the spikes in the prison, and the ranked GPU cuts (refills, native indirect count,
   walker translation), as the frame budget ranks them. The ray-tracing track runs in this order: counts, guards
   on the acceleration structures, a guard on the ray walk that must never fire on good structures, then the hardware
   box test.

Exit: on every benchmark route (city drive and gunfight included), the 99th-percentile frame time at or under 35.7 ms
(28 fps) and the mean at or under 33.3 ms. The project goal stays every frame at or under 33.3 ms.

**Phase 3, M3: Series S stable, long sessions.** The Series S hang (#48) fix, 60-minute runs on the benchmark, picture
issues (texture pops, LOD cross-fade, black characters under VRAM pressure).

**Phase 4, M4: 60 fps on screen.** Frame generation on a steady base, then reach and structure: 8 GB cards, other
drivers, translator cleanups.

**Kept from the earlier order.** Closed and not to be redone: barriers, DCC/L2, compute wave size, clamp batching
alone. Parked until the frame budget calls for them: the memory-watch lock changes, the GTT age sweep (rebase first), the count of left-over code to remove, owner-gated system tests (sched_ext, SMT, stock clocks). Work already at its gate (the
LOD mask, texture pops, open PRs) finishes where it stands. The hook engine stays a diagnostics tool, default off, built
between test runs.

## How work is judged

- **Speed:** interleaved A/B/B/A runs with warm caches in the city and the prison, plus the boat scene for streaming and memory changes. Repeat when the difference is under 5 %, because run-to-run spread is about 20 %. Report mean, p50, p90, p99, max, % of frames over 33.3 ms, renderer busy and GPU busy. A win in one scene that loses in another beyond noise is not a win.
- **Correctness:** a validation run with no new VUIDs and no new loud-fail kinds, plus a 60-frame burst with correct lighting (house, mean luma 72-78, under 0.4 % clipped). The picture gate for visual changes.
- **Evidence in the PR:** the bench summary, the commits measured, and the reference card and driver.

## Open questions

- Which walk routes through the city and the prison represent "the demanding parts"? They should be recorded once and kept fixed.
- Is a minimum target set for 8 GB cards and for the Series S version, or is the reference card the only target for now?
- Should a nightly bench run on the reference card post its summary to the repo, for example as an issue comment?

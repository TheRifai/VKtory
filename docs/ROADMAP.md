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

## Where it stands (2026-12-03)

| Area | State |
|---|---|
| Speed, city run (`city70`) | p50 36.5 ms, mean 47.2 ms (21.2 fps), p99 165.6 ms; renderer 25.7, title wait 18.3, GPU 22.7 ms. From an uncontrolled play session (2026-12-03 22:20, with BCPack tables); a controlled baseline with scripted turns is due. |
| Speed, prison cell (`prison`) | about 22-23 fps, mean 43-45 ms. Measured 2026-11-29; predates several merges. |
| Speed, boat start with its cutscenes | about 22 fps, mean 45 ms, about 86 % of frames over 33.3 ms (2026-12-03, T6). |
| Speed, house (`rt1`-`rt3`) | about 17-19 fps when the view takes in the city. Used mainly as the validation and picture scene. |
| Where a heavy frame goes | City70 in play: renderer about 26 ms, title wait about 18 ms, GPU about 23 ms; the frame is bound by the CPU chain, and streaming makes the tail. The house save's view of the city is the GPU-heavy case: GPU 45.5 ms (learnings/city-view-gpu.md). |
| Picture | Most scenes render correctly: prison RT light, boat and cutscenes, faces, glass, video. Open: hair flicker, headlights, LOD cross-fades, a shadow flicker in a boat cutscene, long-session black world. |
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
- Ray tracing and GI compute (the biggest single dispatches). The ray-walker "memflat" change has a GPU A/B pending (`learnings/gpu-time.md`).
- Overhead that the console does not have: depth-twin copies, texture refills, clamp prologues.
- Memory placement: VRAM vs GTT for hot resources. Hardware BVH node tests.
- Barriers: closed, measured no gain (a read-only skip saves 0.1 %; the 4.8 ms sync class is mostly profiler overhead).

### 3. Speed: spikes and stutter (the p99, not the mean)
- Page remaps during streaming (presents waiting up to about 200 ms), placed image creation in the streaming phase, seconds-long title stalls. (The texture refill loop moved to Phase 1: it is also the largest streaming cost per present.)
- Present pacing: VRR full screen (in review), pacing without VRR, native Wayland.

### 4. Picture parity (TASKS "Parity and correctness")
- Hair brightness flicker. PR #2 (depth twins) is under test.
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
- Recorded walk scripts through the city and the prison, so moving through crowds is measured too, not only standing.
- On-card GPU tests in CI, or a nightly bench on the reference card. The picture gate as part of every PR check.

## Order of work

**Phase 0: a trustworthy baseline (now).**
- Finish `tools/bench`.
- Take baselines on current main in the city, prison and boat scenes.
- Merge the GTT age sweep.
- Settle PR #2 (hair).
- Controlled city70 (scripted turns) and prison baselines with BCPack tables.

Exit: every PR can be judged with one command, and the baseline numbers are recorded.

**Phase 1: the biggest frame-time wins.**
One change per PR, each proven by A/B/B/A in the city (scripted turns), the prison and the boat. In order:
1. The texture streaming path: no null gap when the title swaps a texture chain (the pops), then refill only what changed. Title-side work may run alongside; every A/B reports refills per arm (learnings/prison30.md superseded the all-GTT result).
2. Wine's protection scan: find our caller (the title makes no memory queries; task 10), then fix it.
3. Heap sync on the title thread (TASKS "The serial frame chain").
4. Index slots.
5. GPU: the memflat walker A/B, then clamp prologues.
6. Frames of 100 ms or more: remapper waits at present, waits inside Execute.

Exit: the mean frame time in the city and the prison is under 33.3 ms.

**Phase 2: every frame under the line.**
- Track 3 (spikes, stalls, streaming, pacing), with walk scripts through crowds.

Exit: p99 under 33.3 ms in all reference scenes, warm caches.

**Phase 3: parity and long sessions.**
- Tracks 4 and 5: picture issues and long-session stability, with 60-minute runs in the bench.

**Phase 4: reach and structure.**
- Track 7 (8 GB cards, Series S, other drivers) and track 6 (translator, cleanups). Some cleanups can land earlier when they make a speed change simpler.

Picture and stability bugs that block measurement (wrong lighting, crashes in a reference scene) jump the queue in
any phase.

## How work is judged

- **Speed:** interleaved A/B/B/A runs with warm caches in the city and the prison, plus the boat scene for streaming and memory changes. Repeat when the difference is under 5 %, because run-to-run spread is about 20 %. Report mean, p50, p90, p99, max, % of frames over 33.3 ms, renderer busy and GPU busy. A win in one scene that loses in another beyond noise is not a win.
- **Correctness:** a validation run with no new VUIDs and no new loud-fail kinds, plus a 60-frame burst with correct lighting (house, mean luma 72-78, under 0.4 % clipped). The picture gate for visual changes.
- **Evidence in the PR:** the bench summary, the commits measured, and the reference card and driver.

## Open questions

- Which walk routes through the city and the prison represent "the demanding parts"? They should be recorded once and kept fixed.
- Is a minimum target set for 8 GB cards and for the Series S version, or is the reference card the only target for now?
- Should a nightly bench run on the reference card post its summary to the repo, for example as an issue comment?

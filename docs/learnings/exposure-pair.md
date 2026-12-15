# Black prison picture and flicker: the exposure draw ran with vertex stride 0 (fixed 2026-11-28)

Runs: <scratch>/bisect/b1..b13 (bisect agent) and <scratch>/expfix/e1..e6, f1..f3
(exposure-fix agent). Fix: greenfield/exposure-fix 38f7df87 (off greenfield/cold-cache 0af1f43a).

## Current state (2026-11-28)

- **Cause:** the vertex bind cache of e50ec3e4 ("bind vertex and index buffers only where they changed",
  `VKB_VB_CACHE`, pipestate.rs `DynSet::vertex_changed`) skipped vkCmdBindVertexBuffers2 when a slot held the same
  (buffer, offset, size, stride) as the command buffer's last bind. The stride is dynamic state, and only pipelines with
  vertex inputs have it dynamic (pipejob.rs). A pipeline without it drawn in between (a full-screen pass without vertex
  inputs) leaves it undefined by the Vulkan rule, and RADV writes that pipeline's static strides (0) over every
  binding's (radv_cmd_buffer.c:1261-1264 `radv_bind_dynamic_state`). The next draw from the "unchanged" buffer then
  runs with stride 0: three times vertex 0, nothing rasterised. Read from the two sources, not measured per draw; what
  is measured: the maintainer's manual bisect (boat, warm store, only the .so varied) named e50ec3e4, and the guard below
  alone brings the pair's writes back.
- **Why the exposure:** the title's exposure pass is a draw, not a compute pass: a 3-vertex strip from its shared
  full-screen vertex buffer (stride 8, vertices 3-5 = (0,0) (0,2) (2,0)) into a 1x1 R32G32B32A32_FLOAT **render target**
  (flags 0x300001), two targets in turn (frame n reads A and the metering 1x1 and writes B, frame n+1 the reverse). The
  first two frames use pixel shader 42ac930c, later ones 00fae014; both write (2^EV, EV, target EV, metering.w), which
  cannot be (0,0,0,0). In steady state the draw did not land in any run looked at since e50ec3e4. The pair kept what
  its first frames wrote:
  - shaders translated in the run: one or both of the first draws landed once (likely another order of binds in the
    command buffer while pipelines were still being made; not measured). Both: a visible picture with an exposure
    that never adapts again (b12: both copies stay (2^-10, -10, -10, 0) for the rest of the run). One: every second
    frame black (b13, w1).
  - every shader translated before the run (store warm step): no first draw landed, both copies zero, black scene.
  So "follows pre-translated shaders, not a commit" was the trigger for black, not the cause; the stuck exposure was
  in the good runs too.
- **Fix (38f7df87):** `DynSet::pipeline(strides_dynamic)` at every draw before its vertex binds: the first pipeline with
  dynamic strides after one without forgets every slot, as vkd3d-proton command.c:7683-7688 ("If we didn't use to have
  dynamic vertex strides, but we then bind a pipeline with dynamic strides, we will need to rebind all VBOs"). e50ec3e4
  had ported `dirty_vbos` without this guard (rule 9: every guard). Unit test in pipestate.rs.
- **Verified:**
  - f1, black config (prison, warm store, VKB_REC_THREADS=1): both copies written from the first world frame and
    following the metering together: (2^-8, -8, -8, 0), later (0.0221, -5.5, -5.5, 0). Screenshot f1/s2.jpg shows the
    cell window scene. The maintainer watching f1: "no flicker now".
  - f2, flicker config (boat, warm store, 3 recording threads): both copies (-10.8) -> (-6.6) -> (-7.5) -> (-7.1); eight
    consecutive presents at +35 s all hold the scene (mean brightness 9.7-10.4, none black).
  - f3, prison with 3 recording threads: 40 world s to the run's end, pair (-8, -8), no exit.
- **Before the fix (e1-e4, black config):** pair (0,0,0,0) for the whole run while its draws were recorded every frame
  with a 1x1 target, viewport and scissor, and no copy, clear or fill touched the pair.

## Corrections to the bisect hand-off below

- *Superseded 2026-11-28:* "the title keeps its exposure in a pair of 1x1 UAV textures" and suspects (a)/(b) (slots
  nulled by `hold_new`, `write_null_slot`). The pair is two render targets; no unordered view of them is ever written
  to a slot (e1: 0 UAV slot writes of the pair). The UAV views a8/aa of the b6 trace belong to two other resources that
  are also 0xe0 apart (the title's resource objects are 0xe0 bytes, so neighbours often are). The third 1x1 (the
  metering, flags 0x300004) is the one a compute pass writes.
- *Superseded 2026-11-28:* "heap indices 0xa7-0xaa". The middle word of a slot's three words is the view table index,
  not a heap index. The title writes its tables into fresh heap slots every frame (~75,000 changed slots per Execute).

## Method notes (what worked, what did not)

- A `<shot>.trace` frame is one present-to-present interval, and that was not a whole world frame in either trace:
  e3's held only the final blit (2,577 lines), b6's had 1,019 pipeline binds but not the exposure draw. Check a trace
  for the pass you want before reading it as "the frame".
- The decompiled pixel shader (spirv-cross on the translate cache's `.spv`) settled what the pass can write; reading it
  earlier would have ended the slot theory at once.
- Pipeline statistics read without WAIT returned NOT_READY with values (vertices 3, clip 3/3, fragments 1) in both the
  broken and the unbroken build: not usable as evidence.
- Diagnostic used and not committed: <scratch>/expfix/trackimg.patch (`VKB_TRACK_IMG=<w>x<h>:<dxgi format>`: creation,
  slot writes with outcome, fills, copies, clears and draws of images of one description). Its last addition, a
  copy of the target's texel right after the draw, froze the run on the first world frame (e6, then `free(): invalid
  pointer`); that part is broken, the rest ran clean in e1-e4.
- e5 was closed by the maintainer by mistake and e6 froze through the diagnostic: neither is a code result (rule 23).

## Open

1. The VKB_REC_THREADS=3 exit (EXIT 1 ~15 s into the prison world, cold/p0 and p1) did not come back in f3 (one run,
   40 world s, default switches; p0/p1 had VKB_EARLY_DEPTH set and another cache folder). Not reproduced, not proven
   fixed.
2. texback.rs:143-169 records its copies, barriers and the detile dispatch through `let dev = &self.d.dev; dev.cmd_*`
   on the list's command buffer, past the tape (rule 25). The policy test `list_commands_go_through_the_tape` looks for
   `self.d.dev.cmd_` and misses the alias. With taping (VKB_REC_THREADS >= 2, the default) the command buffer is
   virtual, so the first texture actually written back would hand a virtual handle to Vulkan. Not hit so far: in the
   prison the job is never made ("texback: shader-written texture without title memory"), and f2's 42 boat seconds
   wrote none back.
3. "view of a resource without an image" (1-3 per run, only in pre-translated runs b3-b6, b8, b11): a view written
   before its resource has an image is nulled and its words stay cached (slotwrite.rs:277-280), so it is not written
   again when the image exists. Not the exposure bug; not looked into.
4. victory-gpu's `show_new_later` holds back only shader views of pooled textures (descriptor/host.rs:361-373
   `begun_before`; pool.rs `texture`: no target, depth or unordered access). vkback's `hold_new` (arena.rs:293) holds
   every view kind of every fresh image, unordered views included, whose stores are dropped while held. No case seen
   in these runs.
5. The EARLY_DEPTH 0/1 hair pair (from the bisect hand-off).

## Bisect hand-off (bisect agent, 2026-11-27), kept for its runs and numbers


- **Not one commit.** The black prison picture follows the condition "every shader is already translated when the run
  starts" (shader-store warm step, `vk-store warm`). It does not follow any commit in tex-diff / rec-par / cold-cache.
  - b1: .so 2f0e1773 (cold-cache without the no-drops/store commit), in-run translation: picture OK.
  - b2: cold .so, VKB_SHADER_STORE=0, STORE_WARM=0: OK.
  - b3: cold .so, only the pre-run translations (store off in the run): black.
  - b4: .so 2f0e1773 plus the pre-run translations: black. So the old drop design shows it too.
  - The translations are byte-identical to in-run ones (spv, meta.json, dxil for all 2,541 shaders b2 used). What
    changes is timing: the load is ~30 s shorter (b3/b4/b5 ~48 s from start to world, b1/b2 78-86 s).
- **What the black frame is:** the HUD ("Move around") over dithered black (values 0/1/2). The 3D passes run (same
  pipelines built and draw load as good runs: ~2,330 pipelines, ~29 ms of recording per frame). VKB_PRESENT_CALL=1 is
  black too (b8), so it's not the choice of present source.
- **Cause found so far (measured with `<shot>.dump`, bisect/tools/dumploop.sh + explist.py):** the title keeps its
  exposure in a pair of 1x1 R32G32B32A32_FLOAT UAV textures (x = 2^y, y = z = EV; image ids 0xe0 apart, made ~4-8 s into
  the load, beside a third 1x1 that is the luminance metering).
  - Good runs (b10, b12, and b13's second copy) get (2^-10, -10, -10, 0) at the first scene frame, then they adapt
    (-9.5, -8.57, ...).
  - Black runs (b9, b11): **both copies are (0,0,0,0) from creation to the end** (b11: every second for 80 s). The
    metering 1x1 is written normally (values from round 32 on). Zero exposure gives a black scene.
  - b13 (store off, in-run translation, the build the maintainer saw flicker on): one copy adapts, the other stays
    (0,0,0,0) the whole run. So the flicker is the same fault on one copy of the pair: frames that read the zero copy
    lack the 3D scene. This matches the verify f1 / cold a2 flicker (every second present without the scene).
- Ruled out: NaN feedback (the pair is exact zeros, not NaN); the texture watch (UAV textures aren't watched,
  lib.rs `watch_texture` GPU_WRITTEN); the present pick (b8); tex-diff byte runs (2 fills in the whole run).
- RenderDoc: not used. Replaying a world capture is the known RAM blocker (running-the-game.md, point 7), so the
  `.dump` of the pair stands in for the capture (dump.rs gives the same reason).

## Open (next agent)

1. Find which op writes the pair's first value in good runs, and why its writes never land in black runs. Leading
   suspects (not measured yet):
   - (a) the UAV heap slots of the pair (heap indices 0xa7-0xaa in the b6 trace, written once at load) end up null for
     good. `hold_new` (arena.rs:291) nulls slots of images made while earlier batches still ran, and only retries them
     through `take_retry_slots`. The b11/b12 first windows hold 26/36 consecutive heap slots this way during the load.
     Any path that leaves such a slot null without a retry would lose every write to the pair (the title never writes
     those descriptors again). Timing-dependent, as observed.
   - (b) other silent `write_null_slot` paths in slotwrite.rs write_view (lazy `ensure_image` refusal ->
     refused_slots; "view of a resource without an image", which only b3/b4 showed).
2. The cheapest proof: a diagnostic that names every slot write resolving to a 1x1 R32G32B32A32 UAV image and its
   outcome (view written / held by hold_new / nulled by which path / retried), plus every op that binds it. One run of
   the black config (cold/bin, STORE_WARM default, VKB_REC_THREADS=1, START=prison, ~45 s). The mapping from slot to
   heap index is in the b6 trace (`[45495676, aa, 1]` = heap index 0xaa).
3. Not looked at yet: the VKB_REC_THREADS=3 exit (EXIT 1 ~15 s into the world, p0/p1); the EARLY_DEPTH 0/1 hair pair.

## Run recipe used

`START=prison SHOTS=.. WORLD_SECS=.. XDG_CACHE_HOME=<scratch>/bisect/xdg BIN=<bin dir> EXTRA_ENV="VKB_REC_THREADS=1 ..."
<scratch>/verify/run2.sh <abs run dir>`. Black config: BIN=cold/bin with the default STORE_WARM. Good config:
`STORE_WARM=0` plus `VKB_SHADER_STORE=0`. For pre-run translations without the in-run store, run
`int/store-warm.sh <run dir>` by hand first (VK_STORE=cold/bin/vk-store), then run2.sh with STORE_WARM=0 (b3, b4).
Note: VKB_SHADER_STORE=0 in EXTRA_ENV also skips the warm step (store-warm.sh reads it). Since 2026-12-15 play.sh
then ends with 3 (`NOT WARMED:`) unless STORE_WARM=0 is set too.

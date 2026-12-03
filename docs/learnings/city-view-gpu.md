# The city view's GPU frame: attribution, no regression, and the dispatch swarm (2026-12-03)

Follow-up to `gpu-time.md` and TASKS "House scene: 30 fps": a fresh per-pass GPU split of the
house city view on the two-family branch (00c1bd1, RX 9070 XT, save `house`, runs of 150 s,
armed gpuprof `VKB_FREC_ARM=42,52,40`, 73-77 profiled frames), with a same-method A/B against
`963df8e` (the commit of the earlier split in the TASKS item).

## Method note first: the two bases are not comparable

The TASKS item's numbers (GPU 34.2 ms a frame, RT/GI 7.2) came from issue #222's measurement;
the fresh split reads 48.4 ms op spans (53.6 with barriers and descriptor copies) with RT/GI
14.0. A same-method profiled A/B (gpuprof, same save, same arm window, `compare.py`) settles
it: **963df8e measured 55.5 ms/frame op spans with RT/GI 14.6 — today's build is 7 ms faster
(geometry/screen -5.1 ms: TransformD -2.1, foliage -0.7, vehicle -0.8, wind -0.5), and RT/GI
did not move (14.6 vs 14.0).** No GPU regression; the TASKS item's baseline numbers need
re-measuring under the current method before they are quoted again (rule 19).

## Where the city view's GPU frame goes (77 profiled frames, op spans)

- mean 48.4 ms/frame (53.6 with sync); p50 48.2, p90 51.7; flat across the window
  (frames 25/50 agree within 1 ms — not streaming skew).
- `rest: RT / GI compute` **14.0 ms in 2,226 dispatches** (~7 us each — a swarm of tiny
  latency-bound dispatches; the shape issue #9 reports on another fork's translation),
  with ~16k sync spans a frame (~4.8 ms barriers + descriptor copies).
- `rest: other compute` 9.4 ms (1,689 ops; particles ~1 ms of it).
- `rest: geometry / screen` 8.9 ms (5,932 draws), char gbuffer 2.3, BVH build/sort 2.4,
  clears/copies 2.2, depth prepasses 1.6, culling 1.3, hair 1.3, shadow compute 1.1,
  shadow maps 1.0, BVH refit 0.9, skinning 0.8.
- Top families: CS_RaytracingResolve 2.8, CS_RaytraceVBuffer_RayBinning 1.9,
  CS_Gather_Classified_18 1.2, MS_VS_TransformD|PS_DeferredTextured 1.1,
  CS_GenerateShadowMasks_Checkerboard_NoHair 1.1.
- Unprofiled (lat trace, whole run): GPU busy 45.5 ms/frame mean — the GPU is over the
  33.3 line by itself, so the 30 fps goal needs this wall regardless of the CPU chain
  (the TASKS item already said so; the number is now ~10 ms higher than its 2026-11-30
  baseline and the split says where it sits).

## The title thread's first split

perf (547k samples, whole-run capture at 500 Hz over all threads, PDB beside the run's exe):
title-main is 12.4% of all CPU samples (vkback-live 2.8%). Its top *named* symbol is the
game's `get_vprot_range_size` at **3.33% of all samples = ~27% of the title-main thread** —
one game function, worth naming the caller before anything is changed: what it polls
(memory-protection/working-set state is the suspect family) and whether our HLE answers
drive the rate (TASKS "Loud-fail counters" already suspects `XMemGetWorkingSetStatistics`
over-reports ~2x). Our own PE-side code does not appear in title-main's top symbols; the
raw-address clusters (4 fixed wine/runtime addresses, ~1% each) need the leaf pass with
call chains to attribute (AMD IBS gives chains where precise_ip cannot).

## Tooling (reusable, learned on this machine)

- perf runs via a copy of a distrobox perf binary + its non-core libs (`scratch/perf-dist/`;
  never copy libc/libm/ld-linux — the host's own must be used). Required flags and their
  reasons: `--all-user` (paranoid 2 rejects kernel samples and perf does not retry), no
  `--call-graph fp` on AMD (the precise_ip request behind it fails the whole open; probe it),
  and perf **wraps the launch** — SELinux enforcing denies cross-process attach
  (`scratch/ab/perf-run.sh`; `EXTRA_ENV_IN` passes run env, `FRAMES_PERF=1` adds the leaf,
  `FREC_PDB_DIR` names victory.exe's addresses, `perf` must be on PATH for frames.py's leaf).
- Same-method rule for gpuprof comparisons: `compare.py <runA> <runB>` only over runs with
  the same arm window, save and build line; pass-level numbers are per-frame positions.

## Next

RGP on a standing frame (world+60, after the pipeline-cache window; `MESA_VK_TRACE=rgp`,
`MESA_VK_TRACE_TRIGGER`, `RADV_THREAD_TRACE_INSTRUCTION_TIMING=true`, gpu-time.md): the
serialised marks cannot show overlap — whether the RT/GI swarm's 14 ms is dispatch/barrier
overhead we can batch away or execution time decides the lever. The same capture reads the
context rolls between the tiny dispatches.

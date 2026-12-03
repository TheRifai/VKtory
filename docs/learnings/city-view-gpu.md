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

## RGP capture (2026-12-03, frame 3652, standing view; answered by other means)

The capture worked (`scratch/rgp/city-rgp-frame3652.rgp`, 769 MB; the trigger file's name is
`victory.exe_<date>_<time>_frame<N>.rgp` in /tmp — not the trigger's name). Parsing it with
the format from `ac_rgp.c` (Mesa src/amd/common): 56-byte header, then 16-byte chunk headers
`{id u32 (type:8, index:8), minor u16, major u16, size_in_bytes i32 (includes the header),
padding i32}` — CPU_INFO, ASIC_INFO, API_INFO, CODE_OBJECT_DATABASE (168 MB of pipeline
ELFs), LOADER_EVENTS, PSO_CORRELATION, QUEUE_EVENT_TIMINGS, CLOCK_CALIBRATION, then four
~148 MB SQTT_DATA chunks (one per shader engine).

Conclusions the file supports on Linux RADV:

- **The swarm is execution-bound, not dispatch-overhead-bound.** Serialised op spans 48.4 ms
  against the packed GPU busy 45.5 ms leaves ~3 ms of overlap/gap loss for the whole frame;
  dispatch starts (~2,226 x 1-2 us) are at most that. The RT/GI 14 ms is real shader
  execution - the translated walker quality (TASKS "GPU time", the xlcost item), not
  batching. The lever order flips accordingly.
- **The barriers are ours and numerous**: the run's sync stats count **978,688 title
  barriers per 150 s run (~585 a frame)** against 26,468 attachment barriers; the profiled
  frame's sync spans total 4.8 ms (barriers + descriptor copies, ~16k spans). The TASKS note
  about skipping the read-only barrier groups ("~3-5 % of the barriers", gain not measured)
  sits right here, and so does any batching of the per-dispatch sync.

Limits hit: Linux RADV fills no GPU timestamps into QUEUE_EVENT_TIMINGS (`is_semaphore_
queue_timing_etw` is the Windows ETW path - the 777 queue events carry CPU times only), and
the SQTT wave records (per-wave start/stop, instruction timing) follow AMD's hardware packet
format, which is not in Mesa - only AMD's RGP tool reads them. So per-dispatch GPU times are
not extractable from the file with public code; the two numbers above (packed-vs-serialised
delta, sync stats) answer the lever question within ±3 ms anyway.

Asks (rule 32, if the walker quality is pursued next): the xlcost input assets (a folder of
the title's shader containers for `greenfield/tools/xlcost/run.sh`'s `ALL`, and the console
ISA dumps for rank.md's console counts) live in the maintainer's scratch; and how RGP
captures are read on this project (the tool is Windows-only).

## The title-thread hotspot identified: Wine's memory query scan (2026-12-03, later same day)

perf named `get_vprot_range_size` at ~27 % of title-main. Neither our sources nor the title's
own binary contain that name - it is **Wine's ntdll.so** (GE-Proton's unix side): the
virtual-protection range scan behind `NtQueryVirtualMemory`/`VirtualQueryEx`. The chain:

- the title imports `XMemVirtualQuery`, `XMemGetWorkingSetStatistics` and, directly,
  `VirtualQueryEx`;
- our HLE implements the X-Apis by forwarding: `XMemVirtualQuery` calls Wine's
  `VirtualQueryEx(process, ...)` (`crates/victory-hle/src/modules/xmem.rs:303`),
  `XMemGetWorkingSetStatistics` similarly (`xmem.rs:2396`; TASKS already suspects it
  over-reports ~2x), and `cpuprobe.rs:111` uses `VirtualQuery` too;
- Wine answers by scanning its page-protection ranges (`get_vprot_range_size`), which is
  O(mapped ranges) per query - and the title asks constantly: the scan is ~27 % of the
  title-main thread (~13 ms a frame of the ~50 ms title wall).

**Lever (ours): answer the memory queries from our own bookkeeping.** umem knows every title
mapping (base, size, state, protection) - `XMemVirtualQuery` and `XMemGetWorkingSetStatistics`
can be computed from umem state without Wine, and the working-set numbers stop being a Wine
guess (the over-report suspicion included). Direct `VirtualQueryEx` calls from the title
would still hit Wine; how much of the load is X-API versus direct is the first thing to
measure when this is picked up.

Attempted and dead: AMD IBS sampling for the caller chains - the IBS PMU cannot exclude
kernel (`PERF_PMU_CAP_NO_EXCLUDE`), so unprivileged opens fail EACCES at
`perf_event_paranoid=2` (syscall-verified: no-exclude EACCES, exclude_kernel EINVAL).

## The barrier lever measured closed (2026-12-03, evening)

The house run with a cause-split census (diagnostic counters at the three barrier emission
sites, `barrier_all` included, and a read-only-group census in `barrier_groups`: a group
barrier whose SyncAfter is NONE orders nothing; a call whose groups all order nothing is the
skip candidate; no behaviour change):

- 2,445,468 emitted barriers in 150 s (~1,427 a frame): inline epoch heads 2,047,031 (84 %),
  clamp-prologue barriers 345,932 (14 %), legacy `barrier_all` 6,117, precise-prologue
  barriers 0 (direct mode, no staged copies in this run).
- **The read-only skip removes 0.1 %**: 696,910 of 7,683,246 group barriers order nothing
  (9.1 % of individual barriers), but only 2,579 of 1,742,591 calls (1.5 a frame) are fully
  read-only - a call only skips when every group in it does. The gpu-time.md trace's
  "20-33 a frame" counted more loosely. Skipping is not worth its epoch-placement risk;
  dropped (rule 24). The maintainer's "barrier groups: almost all needed" stands confirmed
  by a live census.
- New observation, not this item: **12,752,653 indirect-argument clamp dispatches** in the
  run (~7,400 a frame, 37 per clamp prologue, 345,932 clamp prologues) - the indirect-clamp
  system is itself a per-frame GPU+CPU workload worth its own look when the indirect tasks
  are next touched.

With this, the GPU levers rank: (1) walker execution (14 ms, xlcost assets pending from the
maintainer), (2) the title-thread Wine vprot scan (section above, ours), (3) nothing else
measured above noise today.

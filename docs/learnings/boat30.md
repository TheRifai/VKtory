# boat30: every frame of the boat cutscenes at <= 33.3 ms (2026-11-29)

Agents boat30 (recorder, step 1) and boat30-2 (recorder finished, baseline, C1a, C2 diagnosis). Branches
greenfield/boat30, greenfield/boat30-2 (worktree <checkout>). Runs in
<scratch>/merge1129/runs/<name>, scripts in <scratch>/boat30-2 (`run.sh`, `tests.sh`). Tool: tools.md "Frame flight
recorder" (`greenfield/tools/frec/frames.py`). Scene: `START=boat SKIP_HOLD=0 SKIP_REPEAT=0 MEASURE=1`, ALL frames of
the world window count; frames with fresh shader work (PE cache misses, vkback translations, pipelines made) are exempt
and reported apart (maintainer rule). Goal runs need both caches warm (vkback store and the PE translation cache).

## Current state

- **Warm baseline b2-b3** (main eb14dacc8 + recorder): 20.94 fps; mean 47.9, p50 34.3, p90 72.7, p99 193.7, max 1478 ms;
  68 % of frames over 33.3 ms. GPU busy 31.0 ms a frame mean; renderer busy 37.7. *Measured, one run.*
- **After C1a (b2-c1, main 44dbfcb1f)**: 23.13 fps; mean 43.5, p99 164.0, max 382 ms; frames >= 100 ms 126 (163).
  *Measured, one run each.*
- **Ranked causes now (b2-c1, slow frames first):** (1) the present waits for the remapper: 9.9 s over 420 slow frames,
  up to ~200 ms, in the DirectStorage stream-in (world 110-125 s); (2) volume: index slots ~11 ms a frame own time,
  draw recording, texture refill fill-prepare (75-84 ms in burst frames), run_list; (3) GPU ~30 ms a frame (1,040 frames
  over the line are GPU-class, 7.7 s above it).
- **flatimpl's GPU cost on the boat:** GPU busy per frame 29.3 (r1, before flatimpl) against 29.6 / 31.0 / 29.7 ms (b2
  runs after): no flatimpl GPU cost separable from the run spread. *Measured.*

- **After C2 (boat30-3, b3-c2, greenfield/boat30-3 0e4c7470b):** 22.68 fps; mean 44.1, p99 177.6, max 391 ms; 68.8 %
  of frames over 33.3 ms. Against b3-warm (main 8e3ffc57b, warm but not MEASURE): 21.99 fps, p99 186.3, max 586.
  Remap mapping work 22.5 -> 15.8 s; the rest is GPU sparse binds (below). *Measured, one run each.*

## Findings

- **Every page-mapping copy destination is in the title's GPU-only view space** (console protection 0x801, no CPU
  access on the console): b3-warm census (viewspace.rs "copy destination pages"): gpu-only 349,280 pages, unmapped
  326,078, cached/write-combined/both/unknown 0. So the CPU view of a copy destination is never needed by a correct
  title. *Solid* (census over the whole boat run).
- **Writers that can reach a GPU-only page** (from the source, boat30-3 writer list): only our emulation of GPU/DMA
  writes: DirectStorage address destinations (raw pread and decoded copy, dstorage.rs `into_destination`) and the
  fence thread's GPU timestamps (victory-gpu queue.rs `Written::write`). DirectStorage page destinations already
  wrote through the pool window. CPU-side writers (title code, ReadFile/fread, XG copy_into, clzero emulation,
  xasync/dsp/apu outputs) cannot target 0x801 on the console either. Readers: vkback `peek_small` (GPU wait values).
  *Solid* (code read). *Missed reader, fixed 2026-12-05:* texcheck's in-place pass read such pages through a raw pointer
  and faulted (vkback-pitfalls.md, "Title memory the CPU may not read").
- **C2 = GPU-only view spaces get no CPU view** (decided with the maintainer instead of lazy views on fault): a pool
  view in a 0x800 space is umem's GPU binding alone (`pool_view_gpu_only`, OP_POOL_VIEW a5 bit 1), no Wine call, no
  umem mmap/map_none; `xmem::write_title` is the one entry point for the emulated GPU/DMA writes (pool window);
  umem `read_backing` serves vkback's wait-value reads; a title CPU touch faults (crash reporter, loud); a kernel read
  into such a page is a rule-32 line (files.rs). The guards count GPU-only blocks read-only without VirtualProtect
  (watch/gpuonly.rs), so CPU aliases of their pages stay covered. XMemVirtualQuery answers such pages as the
  committed read-write region they were. b3-c2: umem mmap 650k -> 296k, map_none 511k -> 181k over the run; backing
  reads 0, unreadable wait values 0. *Measured, one run.*
- **What the remap's mapping work is now: GPU sparse binds.** vkQueueBindSparse 37.4 s summed over 97.5k flushes
  (~0.38 ms each) in b3-c2 (b3-warm 40.5 s over 115k). Next lever for the remap wait: fewer VA operations
  (UMEM_LAZY_UNBIND pairs an unbind with the rebind, bigger merged flushes), and the submission-thread queue in
  front of the release (17.2 s in b3-c2, 15.4 s in b3-warm). *Measured, one run each.*
- **C2 gates and the zeroing lead:** boat and prison picture gates PASS (b3-gate-boat, b3-gate-prison); the null buffer
  views at the title-crash addresses (0x801 placeholder) 23.8 per 1,000 presents against main's 19.1 and 28.0 (ds-p2-base,
  ds-g1-prison): not worse. *Measured.*

- **The recorder's cost is negligible by its parts** (tools.md): frec line ~12 ms a run, own time 2.8 ns a label, perf
  500 Hz < 1 % (synthetic), schedsamp 3.4 % of a core in its own process. boat30-r1's 24.0 fps against bt-f's 25.7 is
  run spread (same-binary spread elsewhere 42.7-51.5 ms a frame), not the recorder. *Measured parts; no in-game A/B.*
- **Nested profile labels were counted twice**: fixed with an own time per label (lat::own_time); the old frames.py
  groups exceeded the frame time. *Solid.*
- **Image creation's big spikes were GTT arena blocks, not our code**: a 256 MiB block in GTT took ~285 ms of renderer
  time (b2-b3: 2,280 ms in 8 frames; perf saw 30 of 857 ms renderer CPU: the rest is kernel page clearing). Fixed by
  C1a (blocks made ahead on vkback-arena): 0 ms in slow frames after. *Solid.*
- **A cold PE translation cache is a CPU storm** (b2-b1, discarded): after a translator change store-warm warms only
  vkback's store; the PE's victory-pipelin threads translated 1,573 shaders in the run (~112 s CPU, 8-10 cores in the
  worst frames). Gap owned by queue row vkback-own-slots (the PE stops translating). Never rate a cold run.
- **Remaps are CPU view changes** (b2-c2diag, DSLOG M lines): page-mapping copies up to 580 ms CPU a second (~12 ms
  each), 5-15k map and 2-9k unmap calls a second at 0.15-0.25 ms each in the stream-in, ~240k mappings in the process;
  dstorage threads wait in folio_wait_bit_common / lock_mm_and_find_vma meanwhile. Since flatimpl the GPU reads title
  memory through umem's window, so a copy's CPU view is needed only where the title's CPU touches it: C2 = lazy CPU
  views (approved with conditions: every non-faulting writer through one entry point, no toggle, gates + a CPU-side
  title check). Prior art: trustno1 fb838e825 (soft views), f12996ca3 (lazy views), hints only.
- **Remap steps** (b2-c2steps, lat events rmhand/rmrel/rmtake/rmdone): 5,779 remaps; reached -> released (the
  submission thread's queue in front of the release) p99 45.7 ms, max 181, sum 12.8 s; released -> taken max 2.8 ms;
  taken -> done (the mapping work) p99 59.2, max 224, sum 23.5 s. So ~2/3 is the view changes (C2 lazy views), ~1/3
  the submission thread's queue (vkQueueSubmit / bind_wait in front of the release). *Measured, one run.*
- **Title absent for seconds**: b2-b3 0.3-1.4 s at world 13-43 s (one title worker on CPU ~0.8 s, half in Wine
  ucrtbase sse2_memmove from title code), b2-c2steps one 2.57 s frame at world 104 s (presenting thread on CPU 18 ms of
  2,572: blocked, not busy). Not in b2-c1. Now the slowest frame class when it occurs. *Open:* needs a stack of the
  presenting thread while the title is absent (a triggered eu-stack dump when no title batch came for > 500 ms).
- **Precompile gap (warm runs):** 3-6 PE cache misses and 12 pipelines made in-game per run (exempt frames). Left alone.
- **Translator CPU:** current main's translate-dir 1.55x the CPU of r1's on 273 compute containers (rusage, interleaved
  pair); scalar_splits (671d6ef83) is being made linear by distshadow.

## Next

1. *Done (boat30-3):* C2 as GPU-only views without CPU view. Next for the remap wait: the sparse binds
   (vkQueueBindSparse ~0.38 ms a flush) and the submission thread's queue in front of the release (17.2 s).
2. The multi-second title absences: triggered stack dump of the presenting thread.
3. C3 slot/descriptor caching (index slots ~11 ms a frame, ~11k "not a view" slots re-resolved per present).
4. Texture refills (fill prepare 10 s over slow frames in b2-b3): the refill loop of cpu-perf-1.

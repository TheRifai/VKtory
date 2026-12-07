# flatva: title memory as one flat GPU range (feasibility, 2026-11-29)

Agent flatva, read-only check (the roadmap). Probe branch greenfield/flatva-probe (worktree
<checkout>): translator switch `VKB_MEMANCHOR=flat` (offline counts only) and
`greenfield/umem/tests/flatva_probe.rs`. Data and tools: <scratch>/flatva/{xl,probe,tools}. The report went to the
maintainer (<scratch>/flatva/REPORT.md).

## Current state

- **The flat buffer side exists already.** umem's sparse-window mode is always on (victory-hle umem.rs `SPARSE_BIAS`):
  every title mapping is bound into 64 GiB sparse windows at device address = title address + a constant
  (capture-replay addresses). The flat model adds no binds. *Solid* (code).
- **What is not flat:** the by-address path of 116 compute programs (t254 directory, copy numbers, faults u253,
  per-lane heap handles) and umem's CPU-side records (`span_of`, `committed_from`, copies). *Solid.*
- **Speed is not the argument.** The static RADV counts drop a lot (below), but the anchor A/B already showed no
  GPU-time change for a similar drop. *Inconclusive for time* (no correct flat build exists).
- **Holes** (2026-12-04): with `UMEM_SPARSE_DUMMY=1` the windows have no residency and every hole is bound to a
  shared 32 MiB zero dummy; a GPU write into a hole shows in every hole and vkback's zero-check reports it (Findings,
  "Always-bound windows"). With 0, holes are unbound pages as before. *Solid* (code).
- The flat model does **not** fix the "partly outside umem" count (it counts holes) or the image-arena fragmentation
  (black world). *Solid* (code).

## Findings

- **Only 116 of 19,112 store programs read title memory by address** (t254 among root SRVs). By stage: CS 116/2,734,
  PS 0/8,526, VS 0/1,165, MS 0/6,687. They are 52 builder programs and 64 `global_*` walkers. *Solid.*
- **Flat probe, RADV static totals over the 116** (base / anchor-hot / flat): waterfalls 15,025 / 6,504 / 2,443;
  `s_wait_loadcnt 0` 26,850 / 19,170 / 13,820; instructions 1.98M / 2.06M / 1.38M; latency sum 3.77M / 2.66M /
  1.83M. Latency-scaled gpuprof ms (32 measured programs, p1+b1 18.05 ms): hot 11.66, flat 7.44. Since the hot arm's
  A/B was flat, read this as an upper bound only. *Solid* (counts), *Inconclusive* (time).
- **dxil-spirv cannot make a per-lane 64-bit BDA load from DXIL.** Root descriptors are BDA, but the raw-load offset
  is u32 (dxil_buffer.cpp:645-677). Builder root views (uniform base, `root_address`) fit root BDA descriptors as
  they are; the walkers need a dxil-spirv extension, 4 GiB views (waterfall shape kept) or a SPIR-V pass. *Solid*
  (source read).
- **RADV ORs its PRT bit 0x4000_0000_0000 into replay addresses**: 0xffffa000_0000_0000 comes back as
  0xffffe000_0000_0000, and 0xffffff00_0000_0000 comes back unchanged. With today's bias only title < 32 TiB maps
  one-to-one (0xffff_c000_0000_0000 would give 64 TiB). *Inferred from three points.*
  *Refined 2026-12-04* (umem always-bound windows, below): only for buffers made with SPARSE_RESIDENCY. RADV
  allocates such a window at the requested address with the bit cleared and ORs the bit into what it returns
  (radv_amdgpu_bo.c, Mesa 26.3.1, read in the source); the low copy at 0xffff_a000_... is its hidden second mapping
  for scalar loads. A window without residency is placed exactly where it was asked to be (umem checks `da == want`).
- **Always-bound windows (`UMEM_SPARSE_DUMMY=1`, umem dummy.rs, 2026-12-04).** Without SPARSE_RESIDENCY RADV keeps
  no second mapping, so each bind and unbind is one kernel VA call instead of about two. Holes are bound to one
  32 MiB zero dummy (SPARSE_ALIASED); an unbind is a bind of the dummy at `offset % 32 MiB`. Consequences:
  - A hole still reads zeros, but only while the dummy is zero: a GPU write into a hole is no longer dropped, it
    lands in the dummy and every hole reads it at the same offset modulo 32 MiB. vkback's zero-check (flatviews.rs)
    looks every 150 presents and fails loudly on a hit.
  - A buffer without residency starts on RADV as one PRT mapping of its whole range (`virtual_bo_init_mapping`),
    and a null bind puts PRT back (`virtual_bo_unmap`): such a page hangs the GPU on a scalar load. So the zero fill
    goes through the bind timeline before any reader, and no null bind is ever sent in that arm.
  - The window's device address is the bias asked for, 0xffff_a000_0000_0000, and RADV's pass that clears bit 46
    on scalar loads is a no-op for it. An address 32 TiB or more above the bias would have that bit: victory-hle's
    pool window stays below 2^45 (`reserve_window`). Capture replay refuses such an address
    (VK_ERROR_INVALID_OPAQUE_CAPTURE_ADDRESS, seen in vkback's `gpu_only_wait_value_is_read_through_umem`, which
    reserved at 0x2a00_0000_0000), so umem refuses an always-bound window there with its own error. *Solid* (test).
  - The zero fill of a 128 GiB window is 4096 binds of the dummy: 94-103 ms in vkQueueBindSparse on the sending
    thread (vkback unit tests, 9070 XT, Mesa 26.3.1; 515 ms under the validation layer), once per window.
  - Probe (TESTLOG T28-resid-probe; `sparse_cost_probe.rs` on diag-sparse-residency): vkQueueBindSparse CPU time
    per op 50-52 % lower at 0-131k bound ranges; window creation 378-387 ms -> 4-5 ms create plus ~196 ms fill.
    The probe is the kernel-call cost alone. *Solid* (probe).
  - Game (4 runs per arm, 2026-12-06, off -> on): p99 city 52.4 -> 48.3 ms, prison 76.1 -> 65.0 ms; frames of
    100 ms or more city 9.5 -> 6.5, prison 17.5 -> 10.5; sparse-bind time down 61-77 % in city, prison and boat.
    The share of frames over 33.3 ms did not change. *Solid* (measured on a diagnostics build of this code).
- **Adjacent windows work:** 16 x 64 GiB back to back at their addresses, and a BDA read across a seam returns the
  right bytes. An unbound page reads 0 (residencyNonResidentStrict = 1). *Solid* (probe). With the always-bound
  windows there is no unbound page: a hole reads the zero dummy (above).
- **Never create huge sparse buffers.** A 1 TiB buffer took ~1-2 s, 16 TiB tens of seconds, and 64-128 TiB was
  refused (`Failed to reserve a PRT VA region (-22)`). After a failure the device placed no more replay addresses.
  The maintainer's display was corrupted during those runs (two of them ran without the GPU lock, a rule break). The probe
  is capped at 1 TiB. *Solid.*
- **PRT reservation cost is per total sparse VA, linear: ~0.88 ms per GiB to create, the same to destroy**
  (flat_prt_cost: 8 x 64 GiB 61-96 ms each, 646 ms in all; 1 x 64/256/512/1024 GiB 57/227/446/905 ms). Many small
  windows cost the same as one big one; only the reserved total counts. A 64 GiB window costs ~60-90 ms once.
  *Solid* (probe, loaded PC).
- **Bind cost is per VA range** (64 GiB buffer, GTT, family 1, call ms):
  - 1 x 2 MiB 0.021; 32 contiguous 64 KiB 0.044; 256 MiB 0.59 / 1.30 unbind.
  - 124 scattered pages in one call: 6.3 / 9.6; the same as 124 calls: 5.1 / 3.8 (batching buys nothing).
  - In a 40k-range buffer: rebind 4.6, unbind 34.3, gaps 3.5; the same bytes as 4 x 2 MiB: 0.027 / 0.031.
  *Solid* (probe, loaded PC).
- **Merge ceiling** (title-contiguous = memory-contiguous, per flush; `mergeceil.py`):
  - prison v1: 561k queued → 120.8k sent → 90.7k ceiling (-25 %); boat mf3: 1.41M → 422.6k → 255.5k (-40 %).
  - The title maps 64 KiB pages at scattered addresses; whole 2 MiB ranges after merging number only 228 / 407.
    2 MiB PTEs buy almost nothing here.
  *Solid* (logs of 11-27/28).
- **Title VA footprint** (play 1129-155119 'asked for' lines, bind logs; `vaspan.py`):
  - The title's ~13 reservations total 61.5 GiB, of which the 24 GiB 0x4 mirror is CPU-only (flags 0x21). That
    leaves ~37.4 GiB GPU-reachable.
  - Binds touch 49-50 GiB across title 0-66 GiB plus 7 GiB of umem's pool window at 2 TiB; peak 23.4 GiB bound.
  - Packed, the GPU-reachable part fits one 64 GiB window. The window count does not matter to shaders (windows are
    contiguous).
  *Solid* for this run.
- **The "texture title memory partly outside umem" count (fill.rs:333) counts holes** (`locate` None), not
  out-of-range addresses. Memory that really is outside umem comes from:
  - the umem caps (8 GiB per allocation / 16 GiB total, not reached in the play run);
  - XMemVirtualAlloc with a title-given base (never committed into umem; count unknown, needs a counter);
  - XMemAllocDefault's host heap above 2^40 (the title has its own hooks).
  *Solid* (code); counts *open*.
  *Superseded 2026-11-29:* counted in memory-timeline.md: no base-given commits (only placeholder splits), caps not
  hit, every physical page in umem's pool; the host heap lies below 4 GiB under Wine and GPU work on it goes through
  the CPU. The holes are the partial re-poll of streamed-out textures (memory-timeline.md).
- **Stores by address are bounded today** (vkback stores.rs, `MEMORY_READ_ONLY` in the directory, mirroring
  victory-gpu "Stores are bounded" after the builder wrote garbage over title objects). A flat BDA store has no such
  guard; it needs a decision before the walkers or builder go flat. *Solid* (code). *Decided 2026-11-29* (maintainer):
  flat stores keep the bounded-stores guard (flatimpl.md).

## Tools

- `VKB_MEMANCHOR=flat` (greenfield/flatva-probe, translate-dir): flat code shape, wrong results, offline only.
  Compare with `<scratch>/flatva/tools/xlcmp.py base.tsv hot.tsv flat.tsv rank.md`.
- `cargo test --release -p umem --test flatva_probe -- --ignored --nocapture --test-threads 1` (GPU lock,
  `timeout 60`): sizes and seam (`flat_sizes_and_contiguity`), bind costs (`flat_bind_costs`), PRT cost
  (`flat_prt_cost`).
- `<scratch>/flatva/tools/mergeceil.py <binds.txt>` (merge ceiling), `vaspan.py <binds.txt>` (VA footprint).

# flatimpl: one title address scheme (title window + flat views), 2026-11-29

Agent flatimpl, branch greenfield/flatimpl (worktree <checkout>). Design: flatva.md and
<scratch>/flatva/REPORT.md. Data: <scratch>/flatimpl.

## Current state

- **The GPU sees title memory at one address scheme.** umem binds every title mapping below 2^37 into one sparse
  buffer, the title window (window 0; `WIN_SHIFT` = `TITLE_ADDRESS_BITS` = 37), at byte = title address. Buffer views,
  root views and vertex/index buffers already used `bias + title address`; since flatimpl the by-address readers do too.
  *Solid* (code; umem test `the_title_window_holds_every_title_address_at_its_own_offset`, GPU).
- **By-address access = one of 64 views.** victory-shader `Lower::memory`: slot `base + min(addr >> 31, 64)`, byte
  `addr & 0x7fff_ffff`. View k covers window bytes `[k * 2 GiB, k * 2 GiB + 2 GiB + 64 KiB)` (the last ends with the
  window); slot `base + 64` is the null view (an address at or above 2^37). vkback writes the 64 views (bindings 4 and
  5) once at setup (`flatviews.rs`). *Solid* (code, tests; whole-store DXIL diff: exactly the 116 by-address CS
  change, 50 of them wanted by the game, 0 failures; card tests 337/337).
- **An access past the window is counted, not silent** (rule 5/32): `Lower::memory` adds a guarded branch that bumps
  dword 0 of a small buffer at slot `base + 65` and stores the address in dwords 1-2; vkback reports new counts at
  each present through `umem::loud::fail` (`pastcount.rs past_reports`). Lanes a caller sends past the window on purpose
  (the builder's range checks, `VICTORY_BVH_BOUNDS`) are left out through the guard. This replaces the u253 notes'
  loudness; holes inside the window stay the memory timeline's (memory-timeline.md).
- **umem has only the windowed mode** (5b68acdb6): `Config::sparse_bias` and the per-chunk mode are gone; the bias
  request is `umem::BIAS_REQUEST`. The chunk `run` stays for `memory_of` (linear textures bound in place) and
  `committed_from` for `locate_span` (a buffer view still ends at a hole: reading through holes would be a visible
  change of its own).
- **Gone:** the t254 directory and its upkeep (umem `refresh_directory` on every mapping, `directory_copy_since`,
  vkback `sync_memory`), copy numbers (`MAX_COPIES` 4,095, `Error::CopyNumbers`), the u253 missing-page notes, the
  bounded-stores guard (vkback/umem `stores.rs`; maintainer decision 2026-11-29, no VKB_STRICT variant: it would need a
  second translation variant), `VKB_MEMFLAT`, the PE side's `memory_use`, OP_DIR_COPY/OP_DIR_GEN/OP_COPIES.
  Commit ed8ea7ddb: +488 / -1,482 lines.
- **The waterfall stays in the code, but runs once per wave in the common case.** DXIL has no per-lane 64-bit load,
  so the slice picks a heap view and RADV keeps its waterfall loop for the non-uniform handle. avatarmanz d13e9e0c6
  (rtbench, D3D12 path) measured that a view picked per lane costs nothing while a wave's lanes share it; a wave's
  addresses lie in one 2 GiB slice almost always. Removing the loop itself needs a dxil-spirv 64-bit BDA load
  (follow-up row). *Inferred* (no GPU A/B yet: see Findings).
- **Unbound pages in the window read zeros, stores there are dropped** (residencyNonResidentStrict, flatva). A BVH node
  read from such a page is tested as a zero node; before, a page "without a copy" was skipped. *Deliberate*, not proven
  against the console (intersect.rs comment).
- **One constant:** victory-shader `emit::TITLE_ADDRESS_BITS`; victory-hle xmem `TITLE_TOP_BITS` and victory-gpu
  upload.rs use it, umem's `TITLE_ADDRESS_BITS` and vkback's view facts are checked against it
  (`flatviews::tests::flat_views_match_the_translator`).

## Findings

- **Past-the-window census (c3-boat, g2-prison):** prison ~150-165k accesses per present, boat 0.7-11M per 150
  presents. In boat nearly all come from CS_RTDistantShadowTrace32 (a1b20bc47e3c9597), the rest from
  CS_RTDistantShadowTraceLeakPlug32 (e8c962358d862e3f); no builder program. Sample addresses 0x35a9fdd2f0,
  0xfb9757d840, 0xc100421030, 0x7ce7e7ed70 (arbitrary words, not one base). The console code (isa-disasm, +0xb98)
  forms the address as `(s3 << 8) | 52` from a value taken after `image_bvh_intersect_ray` (an instance pointer in
  256-byte units), so the pointers come from node data our BVH emulation returns or from memory the walker reads.
  Not new: the old directory clamped those pages to its last, empty entry (zeros), and its u253 notes were read only
  in traced frames. *Solid* (counts, attribution); cause *open* (follow-up row).
- **Latent vkback bug found on the way: staged descriptor writes outlived the heap they named.**
  `use_direct_descriptors` replaced dbuf0/dbuf1/strides and freed the old ones while `pending` still named them; the
  next op copied into freed buffers (RADV segfault in `radv_get_copy_flags_from_bo`, coredump read with mesa 26.3.1
  debuginfo from the distribution's debuginfod server). Fixed in 60837a8af. Tool: `coredumpctl dump <pid>`, gdb with
  `add-symbol-file <radv.debug> -o <load base>` (debuginfod-find is not installed; curl the buildid URL).

- **victory-hle umem.rs kept its own copy of the unix call codes** (`const OP_STATS: u32 = 19` and ten more), not
  codes.rs. Renumbering codes.rs would have sent OP_STATS to OP_GPU_COPY and OP_BUDGET to OP_GPU_FILL. Fixed: it
  includes codes.rs like victory-gpu's vklive.rs. (Rule 3; found before any run.)
- **vk-replay ran umem without sparse mode**, so it had no title window; with step 2 (umem sparse-only) it gets one.

## Tools

- `<scratch>/flatimpl/xl/ab.sh`: copy of uprev/xl/ab.sh writing into <scratch>/flatimpl/xl (whole-store DXIL diff).
- `<scratch>/flatimpl/tests-shwin.sh`: copy of upports2/tests-shwin.sh with its own log dir, the card part under the
  GPU lock.

## Measurements

- **p3-flat** (prison cell, bin3 = 8b1babdd9 with main 0ac027c9a, gpuprof at world 75 s, 41.4 ms serialised): RT/GI
  compute 11.75 ms (1,625 ops), other compute 7.64, geometry 5.60, BVH build 2.59, refit 0.88, characters 5.19.
  prison30's cell gpuprof on main's settings: RT/GI 11.4, other 7.5, geometry 5.4, BVH build 2.1 (35.5 ms). No walker
  gain visible; the same-run base (p3-base) and the MEASURE boat pair were cut by a reboot. *Inconclusive* (no
  same-run A/B).
- Gates: prison PASS; boat PASS 3x, 1 intermittent mission fade-out loop (g2-boat), seen once on another branch too.

## Next (follow-up rows)

1. **Waterfall removal:** a dxil-spirv extension (raw load/store on a flagged root descriptor takes `elementOffset` as
   the high 32 address bits: `rootVA + (hi << 32 | lo)`), dxil-probe flag, translator emits one uniform root handle at
   VA = bias. Needs the shared dxil-spirv build in gf-shaders-data and a new probe build (cache key).
2. **RTDistantShadowTrace32's wild pointers** (census above): the address is `(s3 << 8) | 52` after
   image_bvh_intersect_ray; check our intersect emulation's returned pointers against the console format.
3. **Pack GPU title memory into one 64 GiB window** (hle xmem: our own reservation and free list; ~37.4 GiB reachable).
4. **Bind merging:** memory offsets in the bind log, split the 25-40 % gap by cause (flatva ceiling).
5. **Holes in buffer views:** `locate_span` ends a view at an unbound page; with the window it could read through
   (unbound reads 0), dropping `committed_from` (visible change, needs its own gate).
6. **One copy of GPU-written targets:** see the report (sparse images bound onto the title's own umem pages).

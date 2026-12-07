# Descriptor heap as one array (vk-mutprobe, 2026-12-01)

## Current state (2026-12-02)

The probe (`greenfield/vkback/src/bin/vk-mutprobe.rs`, docs/tools.md "One-mutable-binding
descriptor heap probe") answered the design questions for replacing set 0's seven typed
bindings with two `VK_DESCRIPTOR_TYPE_MUTABLE_EXT` family bindings on the reference card
(RX 9070 XT, RADV GFX1201, Mesa 26.3.1). Everything below is *Solid* for this driver; the
slot payload layout is the driver's own, so it is re-probed after a Mesa bump
(`cargo run -p vkback --bin vk-mutprobe`, seconds). The two-family port (2026-12-02) is
validated in the game: the house scene renders and loads (the fixup chain F1-F4, issue
#57; the run's own nulls below are the load-bearing detail, see the null bullet).

- `VK_EXT_mutable_descriptor_type` and the `mutableDescriptorType` feature are offered, and so is
  `VK_EXT_descriptor_heap` (features `descriptorHeap`, `descriptorHeapCaptureReplay`): RADV 26.3
  advertises it unless `RADV_DEBUG=noheap` is set (`radv_physical_device.c`:
  `.EXT_descriptor_heap = !(RADV_DEBUG(instance, NO_HEAP))`). vk-mutprobe and vulkaninfo on the
  reference system both report it (2026-12-01). A first probe run that printed `false` ran in a
  distrobox container whose Ubuntu 24.04 deps carry Mesa 25.2.8, which does not offer the heap
  extension yet; the final test runs use the host system's Mesa 26.3.1 (issue #57 comment
  7329466891).
- Per-type descriptor sizes (GFX12): sampled/storage image 32 B, uniform/storage texel
  16 B, uniform buffer 16 B, storage buffer 16 B; descriptor buffer offset alignment 4.
- Today's seven typed bindings (layout::make): 235 MiB of set-0 layout and 12,910,592
  per-stage descriptors against `maxPerStageResources` 8,388,606 (the 01688/01687/03428
  VUIDs). One mutable binding with the six allowed types (sampled, storage image,
  uniform texel, storage texel, storage buffer, uniform buffer), count
  `RAW_TWIN + heap_slots` = 3,342,336: per-slot 32 B (the largest of the allowed types),
  set-0 layout **102 MiB**, per-stage descriptors **3,344,393** - the VUIDs go. The
  allowed-type list does not change the slot size as long as one 32-B type is in it (the
  four-type list without UBO/UTB is also 32 B; storage-buffer-only is 16 B). The full-size
  buffer allocates device local and BAR-mapped (`use_direct_descriptors` has room; heap
  16,304 MiB).
- **One slot holds ONE descriptor at the slot start.** The ACO assembly of the test
  shader shows every access kind loading the whole slot (`s_load_b256` at
  `binding_offset + index*32`, offset alignment 4) and running on those bytes:
  `buffer_load_b32` (raw), `buffer_load_format_x` (texel) and `s_buffer_load_b32` (UBO)
  on the first 16 bytes, `image_load`/`image_store` on all 32. There are no per-type
  sub-offsets inside a slot.
- The payload matrix (one valid descriptor in the slot per dispatch, the kinds of the
  same family reading it): **all cells true**. One image descriptor serves sampled fetch
  (`OpImageFetch`), storage read (`OpImageRead`) and storage write (`OpImageWrite`); one
  buffer descriptor serves uniform texel fetch, storage texel read, raw SSBO load AND
  store, and UBO load. The sampled vs storage image type bits (word 7, 2 vs 3) and the
  texel format bits (R32UI) do not gate these ops on RADV. So each family is provably
  one array.
- **A descriptor read through the other family's op faults the GPU.** An image
  descriptor's bytes through a buffer op (and vice versa) produced a GPUVM fault twice;
  a half-written slot faults too. On the console a cross-read reads garbage (the
  descriptor bytes are defined); on RADV it is a device loss. A strict one array (slot i
  holding one descriptor for image AND buffer kinds) carries that risk on any
  shader-kind/view-kind mismatch the title produces, and a nulled slot there can hold
  only one family's null. The seven typed arrays of today's layout keep cross-family
  reads on their own binding's null - any port preserves that guarantee or solves the
  fault otherwise.
- `vkGetDescriptorEXT` with `VK_DESCRIPTOR_TYPE_MUTABLE_EXT` does **not** compose a
  slot: it writes a 6-byte header only. Descriptors are written as concrete types
  (exactly what descjob does today into the typed bindings).
- Null slots read zero through every kind with no fault, using the run's own null forms:
  a buffer descriptor at address 0 with `VK_WHOLE_SIZE` range (descjob's `buf_blob`) and
  an image descriptor with a null view under `nullDescriptor`. In the game (2026-12-02)
  the image null must be the **storage** form: with the sampled form the title hit its
  init assert a few seconds into its init compute (the sampled-form null reads zero
  through every kind - the matrix - but a storage op through it is not null for RADV);
  the storage form serves the sampled fetch too and the house scene loads with it.
- Pipelines over descriptor-buffer sets need
  `VK_PIPELINE_CREATE_DESCRIPTOR_BUFFER_BIT_EXT` (vkback's `pipejob::make` sets it; the
  probe's first build did not and VVL flagged 08117/08600).
- Under the Khronos validation layer the probe's one-binding usage (six shader variables
  sharing binding 0 of a descriptor-buffer set, mutable list, the dispatches above)
  reports **no validation errors** - the shared-binding precedent (vkd3d-proton's
  `VKD3D_BINDLESS_MUTABLE_TYPE`, state.c:8174-8203, same pinned dxil-spirv b540c8a2) is
  confirmed on RADV. A two-binding shape (image family and buffer family as separate
  mutable bindings) is the same result.

## Backend shape (the port)

- **Decided (maintainer, 2026-12-01, issue #57 comment 7321536527): two mutable family
  bindings now** - the shape of the port (vkd3d-proton's `VKD3D_BINDLESS_MUTABLE_TYPE_SPLIT_RAW_TYPED`,
  with the texel buffers moved into the buffer family where the matrix proves they belong):
  - binding 0, the image family (`SAMPLED_IMAGE`, `STORAGE_IMAGE`), count `heap_slots`;
  - binding 1, the buffer family (`UNIFORM_TEXEL_BUFFER`, `STORAGE_TEXEL_BUFFER`,
    `STORAGE_BUFFER`, `UNIFORM_BUFFER`), count `heap_slots + RAW_TWIN` (the raw twins stay
    in its index space).
  Per-stage 4,589,577, set 0 **89 MiB**; the write path shrinks from 9 positions to 3
  (image family at the slot; buffer family at the slot - a typed view its format-carrying
  texel form, an untyped view and a CBV their storage/uniform form - and the buffer family
  at the raw twin); nulls stay per family, so a cross-family read still lands on the same
  family's null like today's seven arrays. `VK_EXT_descriptor_heap` later, with the new
  shader translator, as an optional path with the two families kept as the fallback
  (docs/AGENTS.md rule 38); the strict one array and raw records/addresses are not taken
  (the cross-family fault and the lowering cost).
- The backend half is this branch's change (`layout.rs` two mutable bindings via
  `MutableDescriptorTypeCreateInfoEXT`, `descjob.rs` one `ALL_BINDINGS` of three mask
  bits and three write positions, per-family nulls, `desccheck.rs`'s canary refill on the
  buffer family, `exact.rs`/`flatviews.rs` home at the buffer family, `dev.rs`/umem the
  feature). The translator half (the remapper's binding constants in
  `greenfield/vkback/tools/probe.cpp`, the whole-store diff; `shader.rs::tools_fingerprint`
  hashes the rebuilt `dxil-probe`, so `TRANSLATOR_VERSION` does not change) is the same
  change (rule 23).

## Open

- (resolved 2026-12-01, `vk-mutprobe`) The matrix proved the buffer family with R32UI
  descriptors; the typed view's texel form with a non-R32 DXGI format
  (`R16G16B16A16_SFLOAT`, the form `descjob.rs`'s `buf_blob` really writes for a typed
  view) also serves the structured and raw reads and the UBO reads of the same slot
  bit-exact (`aaaa0000`, then the live `bbbb0000` after a raw store through the same
  slot), its texel fetches convert through the descriptor's format field (the
  `R32ui`-typed shader fetch of the 16f descriptor reads the format-converted value, not
  the raw word), and the raw SSBO store works: no faults in any buffer-family cell. The
  buffer family is one array including non-R32 typed views.

## Notes

- The probe's first search phase (placing a concrete blob at candidate offsets and
  dispatching) was removed: the ISA already gives the answer (offset 0, no sub-offsets)
  and the search read half-written slots (faults).
- The MUTABLE-typed get_descriptor header (6 bytes, varies per run) is dumped, not
  dispatched.
- (2026-12-07, `fastbuf.rs`, port of clankerVI `FastBufDesc`) A composed raw (SSBO/UBO)
  descriptor must round its record count up to 4 bytes, as RADV does
  (`radv_write_buffer_descriptor` -> `ac_build_raw_buffer_descriptor`; vk-heapprobe cell 4,
  822/822 bit-equal on the reference card, 2026-12-05). A start-up probe that learns a driver's
  formula from ranges that are all multiples of 4 (clankerVI's two pairs: 0x1000 and 0x123450)
  cannot tell "range as given" from "rounded up to 4", and the as-given guess writes a smaller
  record count for every odd range (the last partial dword reads 0). `Formula::learn_raw` needs a
  range off 4 bytes among its cases and refuses when two rules fit. *Rule:* a probe that learns a
  formula includes a case for every branch of the formula it may hit (here: an odd range).

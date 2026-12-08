# Picked constant buffers read past the descriptor buffer (issue #75, 2026-12-01)

## Current state (Solid on the RX 9070 XT, Mesa 26.3.1)

- **Sibling, GitHub issue 17 (RDNA2):** the view clamp to slot 2^21-1 read 1 MiB past the descriptor buffer
  with 64-byte image descriptors. Decoded from the reporter's lines (Solid); the clamp now targets the reserve
  slot `HEAP_SLOTS` ("The view clamp past the bindings" below). Gated 2026-12-08 on the RX 9070 XT, also with
  64-byte image descriptors forced ("Runs" below). Not yet run on RDNA2 hardware or on the Series S profile at
  64 B.
- **Cause of the Series S device loss (#75):** a heap-picked buffer read with scalar loads branches on its
  stride entry (victory-shader `lower.rs`, the `picked` path of the scalar buffer load). The constant-buffer
  branch (stride 0: any CBV, or no buffer view) was moved by `raw_twin` to the twin index
  `min(i, 2^21-1) | 2^21`, but as a CBV handle. dxil-spirv maps every heap CBV to set 0 binding 6
  (UNIFORM_BUFFER). vkback keeps CBV twins in binding 4, never in 6.
  - Since #34 (binding 6 = `heap_slots` slots, the last binding of set 0), that read lands 2^21 slots into
    binding 6, i.e. `end + 0xd00000` (13 MiB past the end of the descriptor buffer). That is exactly the fault
    page on the RX 9070 XT (0x1f000000, end 0x1e300000) and on the RX 6650 XT (0x23000000, end 0x22300000),
    although their image descriptors differ in size. Only the 16-byte slots of the last binding line up both.
  - Before #34, binding 6 had 2^22 slots, so these reads hit its null fill: the constants read as zeros,
    silently.
- **How to decode such a fault:** a constant byte distance past the end of the descriptor buffer means
  "last binding, fixed index"; divide by that binding's descriptor size (16 B for buffers on GFX10-12).
- **Fix (branch ss75-devloss, 23293082e):** the constant-buffer branch reads binding 6 at the title's slot
  (the slot's CBV or the binding's null, the bytes the twin was meant to hold).
- **Check:** `<scratch>/ss75b/tools/cbvtwin.py <shader db>` lists SPIR-V that indexes binding 6 at a twin
  index. Before the fix: 639 of 4,552 translations. After: 0 of 4,577.
- **Runs (Series S, 120 world s):** main 440caf954 faulted 2 of 2 (<scratch>/ss75, present ~920). The fix
  ran 2 of 2 clean (<scratch>/ss75b/runs/fix-boat: 2,820 presents; fix-prison: 2,565 presents).

## The view clamp past the bindings (GitHub issue 17, 2026-12-05)

*Superseded 2026-12-05:* the "Open" note that stood here (the clamp to 2^21-1 "not seen in a run yet") was
seen, on RDNA2.

- **What happened:** the translator clamped every view index to 2^21-1 ("the null slot below the twins") and a raw
  twin index to `(2^21-1) | 2^21`. Since the two-family layout (descriptor-heap-array.md) the image family has
  only `heap_slots + 1` = 1,245,185 slots, so slot 2^21-1 of binding 0 lies past it.
- **What the clamped slot reads on each card:** RADV's sampled-image descriptor is
  `32 + (use_fmask || force_64_byte_sampled_image ? 32 : 0)` bytes (`radv_get_sampled_image_desc_size`,
  `radv_physical_device.h`), and FMASK exists up to GFX10.3. The mutable image binding takes 64 B on RDNA2,
  32 B on RDNA4. Binding 0 comes first (`boff [0, ...]`), so slot 2^21-1 is at `dbuf0 + (2^21-1) * dsz[0]`:
  - RX 9070 XT, 32 B: `+0x3ffffe0`, inside binding 1 at buffer slots 1,703,932-933, in the null-filled gap
    between the views over title memory and the raw twins. RADV's null buffer and null image descriptors are
    all-zero bytes, so this reads a null image: harmless.
  - RX 6650 XT, 64 B: `+0x7ffffc0`; the layout is `0x7f00050` bytes, so the read is `0xfff70` bytes (about
    1 MiB) past the buffer's end, on an unmapped page.
- **The reporter's lines decide it (RX 6650 XT, Mesa 26.1.6):** `heap slots 1245184, layout size 0x7f00050,
  dsz [64, 16], boff [0, 79691840]`; `dbuf0 0xffff800008000000+0x7f00050`. Clamped read
  `0xffff800008000000 + 0x7ffffc0 = 0xffff80000fffffc0`, page `0xffff80000ffff000`: the kernel's fault address
  `0x80000ffff000` (SQC data, PERMISSION_FAULTS 3: not valid + read) in the first cutscene, both console versions.
- **The other band, which faults on RDNA4 (2026-12-07):** the clamp let through, unclamped, image indices from
  1,245,185 up to 2^21 - 1. Such an index i reads binding-1 slots `2i - 2,490,370` and the next one as one image
  descriptor: title buffer views (i up to 1,867,776) or the views over title memory and their count (i up to
  1,867,809). The texture unit then reads from an address made of buffer-descriptor bits. That fits five city
  device losses on the RX 9070 XT (12-05 and 12-07: GPUVM fault, client TCP, read, pages 0x6000, 0x68000000,
  0x102023000, 0x49985098000, 0xa10d4450000; the page is the buffer address shifted left by 8). Two more with the
  same kernel signature followed by 12-08 (a test build on main, then main itself); the last, at page
  0xe2f208d31000, is not decoded to a slot. Counted 2026-12-07/08: diagnostic builds (the clamp plus a counter)
  saw such indices in five of their nine valid city runs, 103 to 232 per run, all from one compute shader
  (3fa1fda3, `CS_RaytracingResolve_b1139868`), every logged index 1,651,257. On main that index reads buffer
  slots 812,144-145 as one image descriptor. The count includes lanes the console's EXEC mask leaves out, so it
  is an upper bound on live reads (research city-tcp-fault-20261207.md).
- **How often past-heap indices happen (2026-12-07, T126b, one city run with the count on, graphics included):**
  about 23,600 image indices past the heap from 5-7 shaders, none in the buffer family. The highest, 2^27 - 1, is
  the title's index -1 (offset -32 >> 5), a "no view" value; others reach 83.9M-117M. Two, 3,077,920 and
  4,331,744, are running maxima of one dword of a 116-byte material record in `CS_RaytracingResolve` shaders:
  most likely a lane outside EXEC, not a table in a second heap (open lead, TASKS.md "Past-heap view indices in
  RaytracingResolve"). None fell in the faulting band in that run. Later runs also counted buffer-family indices
  past the heap (shader 29be03cc, 79M to 2^27 - 1), none of them in 1,245,184-1,245,249.
- **Two more overruns the fix closes:** a buffer-family index 1,245,184-1,245,249 reached the views over title
  memory (writable views: a garbage store could write title memory), and a raw twin index clamped to
  `(2^21 - 1) | 2^21` read up to 13.0 MiB past the descriptor buffer's end on every card.
- **How to decode such a fault:** a page past the descriptor buffer's end at `dbuf0 + slot * dsz[b] + boff[b]`
  for a fixed slot (the clamp's target) means "a clamp to a slot the binding does not have". Check the slot
  against `desc_counts` for every descriptor size a supported card has (RDNA2: 64 B images). When the log has a
  `descriptor buffers (direct)` line, use its dbuf0: the first decode of the 12-08 control run used the earlier
  dbuf0 and named the wrong slot.
- **Fix:** view indices clamp to the family's reserve slot `HEAP_SLOTS` (victory-shader `VKBACK_HEAP_SLOTS`,
  vkback `layout::HEAP_SLOTS`, a test asserts them equal), twin indices to `HEAP_SLOTS` before the OR with
  2^21 (slot `2^21 + HEAP_SLOTS`, the buffer family's last). Both reserve slots stay null (desccheck refuses a
  write there). vkback's own slots past the reserve (the view count, then the views over title memory,
  `layout::flat_base`) are addressed bounded: the first try at this clamp (9c21137, reverted by PR #1) sent the
  flat views, then at slot `HEAP_SLOTS` itself, to the reserve. With `VICTORY_VIEW_PAST_COUNT=1` (kind `ab`, off
  by default: it grows compute code by about a fifth, and lanes EXEC leaves out count too; the diagnostic build
  that also counts graphics stages cost about 3 ms of GPU time a frame in the city) compute shaders count the
  indices that reach the reserve, per shader (vkback pastcount.rs, the loud kind "view index at or past the
  heap's end"). Off, the store changes in three ways (19,158 shaders, 18,776 changed). The clamp's immediate
  changes (16,906 shaders change in nothing else). The view clamp no longer shares a UMin with the
  `SLOT_STRIDES` / `VIEW_ADDRESSES` table clamp, which stays at 2^21 - 1 (1,681 shaders, most adding one or two
  UMins; the most is 58, in one compute shader). The views over title memory lose their clamp (111 compute
  shaders). City and prison A/B/B/A found no frame-time cost.
- **Local check without RDNA2:** RADV's driconf option `radv_force_64_byte_sampled_image=true`, set as an
  environment variable of the same name (Mesa `xmlconfig.c` `driParseOptionInfo`), gives the RX 9070 XT the
  RDNA2 geometry (`dsz [64, 16]`).
- **Runs (2026-12-08, RX 9070 XT, the fix on main 5b93e9c):**
  - With 64-byte descriptors forced, main lost the device in the city: SQC data read fault, page
    `0x800010dff000` = direct dbuf0 `0xffff800008e00000 + 0x7ffffc0`, `0xfff70` bytes past the end. That is
    the reporter's slot and offset. The fix ran rt3 and the city clean at 64 B.
  - At 32 B the fix had no TCP fault, no device loss and no load hang in 16 city runs. Main lost the device
    once in 6 city runs in the same sessions.
  - Pictures against main (city turns, prison, boat cuts): nothing black or missing. The fix showed two
    one-frame sun-loss frames and main none in 1,170 shots per arm; a repeat showed none on either. Sun loss
    is a known fault on main (about 1 frame in 1,500 in the city), so this is within chance.
- **Not a fix for the hair flicker** (hair-flicker.md): the flicker showed with and without 9c21137's clamp.

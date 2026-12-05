# Device losses: GCVM TCP read faults (devlost-3, 2026-11-27)

## Current state

- **Cause (measured, devlost3/bt1):** a GPU read of a vkback image in a *fresh* arena block. The fault
  page 0x8006_f368_0000 is the first page of an IMAGE (0xb000 B) bound 18.9 ms before the fault, inside a
  256 MiB VkDeviceMemory allocated 29.4 ms before it (with ~40 other new images, all on vkback-live).
  Not title memory, not umem chunks, not the sparse binds.
- **Cross-check (vk.log `arena blocks`):** every lossy run died while the arena grew mid-world (x2 23->26,
  b3 23->26, d0 21->24, bt1 25->31); clean runs go through the same growth (x1/x3/x4/b1/b2/n1 to 30-34
  blocks), so the risk comes with each fresh block. A GTT cap (VKB_GTT_BUDGET_GB=12) stops the growth at
  18 blocks, and those runs (v1, v2) ran clean: the wrong stress.
- **Fix (greenfield/devlost-3), two layers as on the D3D12 path:**
  1. memory: `arena::Arena::alloc` hands out a fresh block only once the GPU has passed a submission made
     after its allocation (`Block::ready`), a spare block per type made ahead; images with memory of their
     own and depth twins wait the same way (`own_memory`) (f5dfa6a6);
  2. slots: port of victory-gpu `show_new_later` (b299105a): a slot that would show an image made while
     batches submitted before it may still run keeps its old content and is re-read from title memory once
     they ran (`hold_new`, `take_retry_slots`). Covers every image path (linear in place too).
     *Superseded 2026-11-27 (regress, play-fix 2d4f44a9, textures-garbled.md):* keeping the old content
     garbled textures (its keep was already released, and the retry was a slot-cache hit); the held slot
     is null and uncached until the retry now.
- **H1, measured (h1, h3):** the faulting reader is a batch submitted *before* the fresh memory existed,
  reaching it through a descriptor slot rewritten in place (direct descriptors) after its submission. h3:
  slot written -4.6 ms, the first batch submitted after the write went out +3.8 ms, after the fault.
- Stress: `VKB_ARENA_BLOCK_MB=16` (16x the fresh blocks). Runs below.
- Cost: under the stress ~200 waits per 5 s; unstressed (d1) rare waits, ~60k slot holds a run (each a
  one-Execute delay of a new texture in that slot). The fps of d1 (6.3) was the bind log's slot lines
  (one ioctl + line per slot write, fixed in 6e52e952: only fresh images), not the rule: h2 (no rule, same
  logging) was as slow, v1 (no slot lines) 19 fps.

## Decoding a fault address

- The kernel line `in page starting at address 0x0000XXXX...` is the GPU VA's low 48 bits, exact: gmc_v12_0
  builds it from `src_data[0] << 12 | (src_data[1] & 0xf) << 44`, and bt1's fault fell exactly on a mapped
  object of the VA report.
- umem's sparse windows sit at title + device bias = title + **0xffff_e000_0000_0000** on RADV with
  sparse_bias 0xffff_a000_0000_0000 (RADV adds its PRT bit, 2^46). A window page therefore shows as
  0xe00x_xxxx_xxxx. *Superseded 2026-11-27:* the earlier guess "fault minus 0x8000_0000_0000 = title
  address" (umem-binds.md, perf-spikes.md hand-off 6) is wrong; 0x8xxx_xxxx_xxxx is RADV's normal VA range
  (0xffff_8000_0000_0000 up: umem chunk buffers, vkback arena blocks, images, buffers). That x2's page
  matched a bound title page was a coincidence (title pages cover most of 0x1-0xd GB).
- Tool: `UMEM_BINDLOG` now also carries VK_EXT_device_address_binding_report (`va bind|unbind base len type
  handle [internal] thread=`) for every object of the device, umem's chunks (`chunk new|dead`), the image
  slots (`slot i img= serial= done=`) and the real vkQueueSubmits (`submitted n`), all on CLOCK_MONOTONIC as
  the kernel log. <scratch>/devlost3/tools: decode.py (fault page -> objects), h1.py (H1 vs H2),
  block.py, cover.py.

## What it was not (ruled out with evidence)

- Sparse bind ordering: in b3 the fault page's title twin was never bound; in v1 nothing was mapped at the
  fault band at all; bt1's page is a vkback image.
- umem chunk frees: v1 had 0 chunk deaths in 171 s. (The reap rule was tightened anyway, below.)
- The ~150 KiB buffers re-made every 100 ms on the same VA (v1): the swapchain's own, inside
  vkAcquireNextImage on the submission thread (bt1 backtraces), and only during loading.
- The submission-thread present and descjob: d0 lost the device on main 4fd2fc72 without them.

## H1 or H2: H1

- h1 (stress, no rule): image bound -33.4 ms in a 16 MiB block allocated -41.6 ms; its slot 63790 written
  -33.4 ms at renderer serial 4590 with the GPU at 4575; the GPU stayed at 4575 from -29.9 ms to past the
  fault, so the running batch (4576ff) was submitted >= 48 ms before, before block and image.
- h3 (stress, no rule): image bound -4.6 ms in a block allocated -10.2 ms; slot 62079 written -4.6 ms at
  serial 3571, GPU at 3557 (14 batches in flight); first batch submitted after the write: +3.8 ms, after the
  fault. Nothing submitted after the slot write can have read it.
- Not frames in flight: h1's GPU had finished everything up to the last present; the batches running were
  the current frame's (a streaming burst, ~33 batches a present). An earlier Execute of the frame still ran
  when a later one's slot write landed.

- H1: a batch submitted *before* the allocation reads a slot that the in-place descriptor buffer
  (direct descriptors) now points at the new image; the kernel orders only CS submitted after a mapping
  behind its page-table update (async SDMA job). On blocks that exist already, the same race reads a
  wrong image silently (a parity issue, not only a fault).
- H2: even CS submitted after the mapping read it before the page tables were written.
- Reference: victory-gpu writes the host heap's descriptors in place before the submission
  (descriptor/sync.rs `sync_heaps`, into vkd3d's shader-visible heap), with nothing for batches in flight;
  vkd3d-proton writes CopyDescriptors in place too. D3D12 makes the application keep a descriptor's
  resource alive and its slot untouched while work that reads it runs. host.rs:4392 notes views in flight
  at device removals on the D3D12 path too (#70).

## Also: umem chunk memory outlives recorded reader work

- `binds::reap` freed a chunk once its unbinding flush ran; that flush waited only for reader work
  *submitted* before `bury`. vkback records on its renderer and submits on its submission thread, and reaches a
  chunk's own memory (linear textures bound in place, the t255 copies) besides the windows: a batch recorded
  before the chunk died but submitted after its flush would read freed memory. Now the reader reserves the
  highest serial its recorded work will signal (`Memory::reader_reserve`, vkback `bump_serial`: serial + 1)
  and `reap` waits for the reader timeline to pass it as well (CPU check, no GPU wait, no cycle). Test:
  umem sparse_mode `a_dead_chunk_waits_for_recorded_reader_work`. Not the cause of these losses (no chunk
  deaths), the residual of umem-binds.md made safe.

## Also: vkback's own `serial + 1` tags and a setup flush inside an Execute (2026-12-04)

- vkback tags what recorded work may use with `serial + 1` (retired images and views, list temporaries,
  unaligned-view homes) and frees it once the timeline passes the tag. An Execute submits its lists only at
  its end, but a setup flush in the middle of it (memory of its own, a fresh arena block, a full fill or
  upload ring, a full setup job) took that serial for the setup batch alone, so the lists went out one
  serial later and the tagged objects were freed after the setup batch, before the lists ran. umem was safe
  (`reader_reserve` at every bump); vkback's tags were not moved. Found by reading (bug hunt F1), no run
  showed it yet; the likely symptom is wrong textures from reused arena ranges, a fault with memory of its
  own.
- Now `bump_serial` moves those tags to the lists' serial while lists are open (retire.rs
  `move_list_tags`), and `retire` counts objects freed while open lists may name them (stats line:
  "objects freed while open lists named them", must be 0). Tests: retire.rs, live/twinslots.rs (`flush_serial_`).

## Also: hangs and stale texels from older RADV (2026-12-05)

vkd3d-proton's workaround table (`libs/vkd3d/device_workarounds.c`) records two RADV bugs this code can reach:
a scalar (SMEM) load of a NULL sparse page hangs the GPU on a bogus page fault instead of reading 0 (fixed in
Mesa 26.2; umem's sparse title windows leave unmapped pages bound to nothing), and coherent images mishandled in
the Vulkan memory model, MakeTexelVisible (fixed in 26.3.1). Neither bites on the reference system (26.3.1).
vkback warns at start below 26.3.1 (`dev.rs` `MESA_MINIMUM`): read a hang report from an older driver with that
in mind. Not seen in our runs; source: the vkd3d-proton table only.

## Same class, not covered by the arena rule (rule 21)

Fresh memory reachable through slots: images with memory of their own (larger than a quarter block, or
when no block could be had), depth twins (twin.rs), linear textures in place over a fresh umem chunk.
Fresh memory read only by work recorded after it (fill/run temps, staging) is safe under H1, not under H2.

## The D3D12 path had the same bug (2026-11-25, linux/avatarmanz, worktree .claude/worktrees/agent-a4511a0f944757700)

- 0322b39a `VICTORY_WAIT_RESIDENT`: host.rs:250-300 `mapped()` sends a tiny copy on a private queue after an
  allocation and waits for it; its comment says MakeResident alone did not fix it (run n11).
- 3b73cb0e `VICTORY_RIPE_BLOCKS=12`: pool.rs:78-135, 201-256 `Ripe`/`ahead()`, a block used once
  block.made <= finished, 12 spares: the same rule as vkback's arena. Losses continued (steps-ab2, start-3);
  the cause was "unknown" there.
- 4cd2d133 `VICTORY_SHOW_NEW_LATER` (on): descriptor/host.rs:333-348, 3237, `show_new_later`/`NEW_PENDING`:
  the layer that ended them, ported to vkback as `hold_new`.
- 4679615a counts view-slot rewrites while a submission is in flight (`VICTORY_VIEWS_REMADE_QUIET`); descriptor
  leases are held to the fence (0604fb07 and later).
- Miss (rule 15): parity.md had no row for these mechanisms, so vkback found the bug again from scratch.
  A parity row "fresh resource shown to batches sent before it" (victory-gpu 4cd2d133/3b73cb0e) belongs
  there.

## Kernel explanation (what 3b73cb0e called unknown)

A new VkDeviceMemory is mapped into the GPU VM by an asynchronous page-table update (amdgpu GEM_VA ->
SDMA/CPU job, `vm->last_update`). The kernel makes every command submission *after* the mapping wait for
that update. A submission made *before* it does not; when such a batch reads a descriptor slot by index
that was rewritten in place (direct descriptors, or D3D12 shader-visible heaps) to name the new resource,
it can reach the VA before its PTEs exist: GCVM PERMISSION_FAULTS 0x3 (valid/read), client TCP, then the
ring timeout. The window is ms to tens of ms, longer while the SDMA queue is busy (umem's sparse
binds/unbinds go the same way; c0 had 1,935 unbinds in the 200 ms before its fault). Measured: bt1 (fault
19 ms after the image bind, 29 ms after the block), h1 and h3 (reader submitted before the block existed).

## Runs (<scratch>/devlost3, run.sh; UMEM_BINDLOG + VA report on every run; 90 world s cap)

| run | build | stress | device loss | note |
|---|---|---|---|---|
| v1, v2 | int-next + log | GTT 12 GB | no, no | arena capped at 18 blocks: the wrong stress |
| bt1 | int-next + log (thread names) | none | **yes** | decoded: image in a 29 ms old 256 MiB block |
| h1 | no rule (spares unprotected) + slot log | 16 MiB blocks | **yes** | H1: reader submitted before the block |
| h2 | same | 16 MiB | no | |
| h3 | same | 16 MiB | **yes** | H1: first batch after the slot write left after the fault |
| b1, b4, b5 | fresh-block rule only, main 547acaf6 | 16 MiB | no, no, no | |
| c1, b2, b6, c2 | rule + slot deferral, 547acaf6 | 16 MiB | no x4 | |
| d1 | rule + slot deferral, 547acaf6 | none | no | 6.3 fps: slot-log cost, see above |

| b3, e1 | rule + slot deferral, merged main f2631181 | 16 MiB | no, no | |
| d2 | same + slot-log volume fix (6e52e952) | none | no | 17.3 fps settled (v2 17.2, perf8 x1 17.2) |

Without the rule 2 of 3 stressed runs lost the device (plus bt1 unstressed); with it 9 of 9 stressed
runs were clean, and 2 of 2 unstressed. Slot holds: ~45-67k a run (one Execute late each).

## Open

- Silent wrong reads on reused slots: a batch still running when a later Execute rewrites a slot it reads
  by index now keeps the old image only for *fresh* images (`hold_new`); on images that already exist it
  reads the new one at once. That matches the console (a CPU write reaches running GPU work at once), but
  vkback's GPU runs a frame slower than the console's, so the window is wider. Not measured; the first
  step is victory-gpu 4679615a's count (vkback-initiated slot rewrites while a submission is in flight:
  placed.rs's level re-make nulls, supersedes, retry rewrites). Its "quiet" switch is not needed for
  faults any more.
- Linear textures in place over a *fresh umem chunk*: covered by `hold_new` (made at creation), not by
  the memory rule (umem does not tell a chunk's age).
- umem binds.rs `flush` clears `dirty` before vkQueueBindSparse but stores `queued` after it returns
  (streaming-4, its own commit): a `bind_wait` in that window waits for n-1. Same class (ordering),
  would show at 0xe00x... addresses; none of the losses here matched.

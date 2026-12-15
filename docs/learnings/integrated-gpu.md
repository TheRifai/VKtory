# Integrated RADV GPUs (handheld APUs)

## Current state (2026-12-02)

*Solid* for device selection: umem, vkback and the tools now pick a RADV GPU by driver ID
rather than by `deviceType == DISCRETE_GPU`, so the greenfield code runs on an integrated APU.
The APU itself, and the sparse-bind failures seen in two tests below, are still open findings.

Test machine: handheld with AMD Ryzen AI Z2 Extreme / Radeon 890M Graphics (RADV STRIX1,
GFX 3.5 / RDNA 3.5), `VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU`, driver ID `MESA_RADV`,
Vulkan 1.4.350, Mesa 26.2.0-devel (git-b73996432f), 16 GiB system memory, one NUMA node.
Nothing here says anything about the reference card's numbers.

### What was wrong

`umem::Memory::new`, `vkback::Dev::new`, `vkback::shader::probe_host`, `vk-mutprobe` and the
native GPU tests all chose the first `DISCRETE_GPU` and stopped with `no discrete GPU` when
none existed. That rejection happened before any capability check: RADV on the APU offers
sparse binding, sparse residency, capture replay and the opaque-FD export umem needs.
The device type is not a capability; the driver ID is. `umem::choose_device` now picks a
`DRIVER_ID_MESA_RADV` device, prefers a discrete one when a machine has both, and reports the
devices and drivers it saw when there is none. `Config::device_index` still overrides it.

Before (this machine, `cargo test -p umem --test gpu`, commit 891075b):
11 of 12 tests failed at setup with `Memory::new: Setup("no discrete GPU")`.
After: 10 of 12 pass; the other two fail with `ERROR_DEVICE_LOST` (below).
`cargo run -p vkback --bin vk-mutprobe` now chooses this GPU and completes.

### Memory properties on this APU (vulkaninfo, 2026-12-02)

Two heaps: heap 0 is 5.33 GiB (budget 5.08 GiB) host-visible, heap 1 is 10.67 GiB
(budget 10.17 GiB) `DEVICE_LOCAL`. Eleven memory types. Heap 1 has device-local types
that are host-visible and host-coherent but never `HOST_CACHED` (types 3, 4, 9); heap 0
has host-cached types (5, 6, 10). So `umem`'s existing queries still find three distinct
kinds: VRAM = device-local + host-visible + coherent, not cached; GTT cached = cached,
not device-local; GTT WC = host-visible, neither cached nor device-local. The VRAM/GTT
distinction here is a CPU cache property, not a PCIe boundary: a "VRAM" chunk is carved
out of the same system RAM. The `cpu_read_ok` figures in `umem/src/warn.rs` (VRAM
0.02 GB/s) come from a discrete card and have not been measured on this APU.

The total title memory budget here is the sum of both heaps (~15.2 GiB budgets), shared
with the desktop, not a discrete card's 16 GiB plus system RAM. Placement decisions
that assume a separate VRAM pool need re-measuring before they can be trusted on a handheld.

### vk-mutprobe on this APU

`VK_EXT_mutable_descriptor_type` and its feature are present; `VK_EXT_descriptor_heap` is
**absent** on Mesa 26.2.0-devel here (present on the reference system's Mesa 26.3). The
full 102 MiB device-local and BAR-mapped descriptor allocations both succeeded. This is a
driver capability difference, not an APU limitation; `vk-mutprobe` records it in its header.

### First game runs (GE-Proton11-15, boat checkpoint, build 9fb8185)

The title boots and the renderer comes up on the APU; the first run reached one present and then
died. Series X (`VKTORY_CONSOLE=series-x`): `vkQueueBindSparse failed for batch 8913 (1 binds):
ERROR_DEVICE_LOST` after ~12 s of renderer time. The kernel log at that moment has many
`amdgpu 0000:64:00.0: [drm] *ERROR* Not enough memory for command submission!` lines. The last
memory line is `VRAM 2871/5762 MB, GTT 8990/5461 MB (use/budget)`; the profile reports PSI memory
stalls 5.6 s, 1.1 M pages swapped out and 256 MB of this process swapped. This is host-memory
exhaustion on a shared-memory APU, not a shader or picture fault. The same binary and checkpoint
under `VKTORY_CONSOLE=series-s` ran 150 s at 30.0 fps / 33.3 ms median, 37 draws a frame,
no device loss and no loud errors (the F9 frames captured there were a flat green clear, so the
checkpoint does not show a comparable picture in Series S mode). A later identical Series S run
was not stable: it rendered at 30 fps for ~30 s and then ended with `vkQueueBindSparse failed for
batch 8821 (11 binds): ERROR_DEVICE_LOST`. The 150 s result is one observation, not a guarantee.

The benchmark run also has no valid `in the world at` marker: `autopress` needs three samples of
>= 1000 draws/frame, while the runs only show 4-37 draws/frame. An attempted marker derived from
those low draw counts was wrong — the title never loaded into the world — so the 1799-frame /
33.3 ms report from that trace is an early screen, not a benchmark. World-relative frame numbers
need a confirmed world load (scripted A/Enter past the notices) and a marker tied to that point.

Baseline for any memory fix: build 9fb8185, boat save, GE-Proton11-15, 1920x1080, Series X,
no code change. Compare interleaved runs (A B B A) with the kernel journal error count, the
`VRAM/GTT use/budget` line, swap and PSI figures, fps from the latency trace, and loud errors.
Baseline video of the initial screens: `<run>/initial-window.mp4` and `after-keys.mp4`.

**Measured prerequisite (2026-12-02, `umem/tests/identity_probe cpu_bandwidth_by_kind`):**
the APU's device-local "VRAM" is still slow for CPU reads: Vram write 10.08 GB/s, read
**0.11 GB/s**; GttCached write 13.93, read 41.91 GB/s; GttWriteCombined write 13.88, read
0.11 GB/s (64 MiB through each kind's dma-buf mapping). So placing cached CPU views in VRAM to
free GTT is not acceptable — the discrete-card cost rule holds on this APU too.

A/B/B/A summary (Series X, boat save, GE-Proton11-15, same warm shader store; kernel ENOMEM in
the run window and sparse batch at death): A1 baseline 689 / 7165, B1 cap 3072 0 / 200, B2 cap
4096 0 / 501, A2 baseline 571 / 8801. Then A3 baseline 649 / 8571. The cap arms always had
`OutOfMemory(GttCached)` warnings for title commits before dying; baseline arms never did.

**Inconclusive, not a fix (2026-12-02):** `VKB_POOL_TRIM_MS=3600000` (no command-pool trim)
on the baseline binary. D1 ran the full 75 s with 1 kernel ENOMEM and no device loss but never got
past the first present (0.2 fps, loading). The repeat D2 lost the device at sparse batch 7951 with
700 ENOMEM, so the difference is run noise, not the switch. A3 is the closing baseline arm.

**Rejected run-control experiment (2026-12-02):** user-space `posix_fadvise(POSIX_FADV_DONTNEED)`
on the game dump's RPF files every 2 s during a run: C1 had 2 kernel ENOMEM, C2 at 0.5 s had 264
against A1/A2's 689/571; both still lost the device. Noise dominates; no fix.

**Rejected candidate (A/B/B/A, 2026-12-02):** an opt-in `UMEM_GTT_CAP_MB` ceiling in
`umem::alloc::can_grow` (default 0 = uncapped). Runs, all Series X / boat / uncapped baseline bin
or capped candidate bin: A1 baseline 689 kernel `Not enough memory for command submission`,
device lost at sparse batch 7165; B1 cap 3072 MiB 0 kernel errors but `OutOfMemory(GttCached)`
on the title's own commits, device lost at batch 200; B2 cap 4096 MiB 0 kernel errors but the same
title OOM, device lost at batch 501; A2 baseline 571 kernel errors, device lost at batch 8801.
The cap avoids the kernel failure by refusing title memory, which is known-incorrect (AGENTS.md
rule 29) and dies earlier. Not kept. `GTT 8990/5461 MB` and PSI 8.2 s / 1.57 M pages swapped out
in A2 confirm the underlying pressure.

Research (2026-12-02) found no ceiling on GTT growth in `umem::alloc::can_grow` (it returns true
for every non-VRAM kind), while VRAM OOM spills into GTT-WC; `VKB_GTT_BUDGET_GB` caps only the
number the texture line reads, not allocations. The first A/B tests an opt-in
`UMEM_GTT_CAP_MB` cap at umem's growth point, default 0 = uncapped so the console path is
unchanged. If the cap does not remove the kernel ENOMEM, the next candidates are APU-only
placement into the device-local heap (needs a CPU-bandwidth measurement first), keeping command
submission BOs resident, and user-space `POSIX_FADV_DONTNEED` on game-file reads. Kernel
parameters are out of scope (AGENTS.md, "Hard constraints").

### Initial-screen text (baseline, Series S run 20261202-230957)

A window capture of the game's child window (`ffmpeg -f x11grab -window_id <child window id>`;
id from `vkback live: presenting into ... child window 0x...`) shows the UI TEXT SIZE and LEGAL
NOTICES screens with most body glyphs missing while the large headings render whole. Frames:
`<run>/winframe-07.png` (UI TEXT SIZE) and `<run>/winframe-12.png` (LEGAL NOTICES, same pattern as
the report), with the clips `<run>/initial-window.mp4` and `<run>/after-keys.mp4`. The same run's
vkback line reports `texture refused (VRAM budget)` 3,106 times, so the font atlas may be one of
the refused textures; not proven. Pressing A/Enter through the prompts reaches the next notice
screen, then a blank loading screen. No fix attempted yet.

### Open finding: sparse bind loses the device when host memory runs out

Two umem GPU tests, `large_commit_extents_and_chunk_reuse` and
`vram_full_spills_to_gtt_write_combined`, abort with
`umem: vkQueueBindSparse failed for batch 2 (... binds): ERROR_DEVICE_LOST; last submitted
batch 1; ending the run`. Both decommission memory and rebind sparse ranges afterwards.
The kernel log at that time shows repeated `amdgpu 0000:64:00.0: still active bo inside vm`
warnings at process teardown. A raw Vulkan probe (`umem/tests/sparse_probe.rs`) on the same device
accepts a 64 KiB bind, a re-point, and a null-memory unbind of the same umem chunk, with a fence
wait: the basic operation works. `UMEM_BIND_MERGE=0` does not avoid the loss. VVL 1.4.363 logged no
VUID before the loss. Not yet determined whether this is an APU-specific driver issue or a fault in
umem's batched/timeline bind sequence; needs a smaller reproducer before any claim about the cause.

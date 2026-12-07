# Loud failures (AGENTS.md rule 32) and VKB_STRICT

## Current state (2026-11-29, greenfield/loud-fail ca913eac1, not merged yet)
- `umem::loud` (greenfield/umem/src/loud.rs) is the one sink for rule-32 errors on the unix side (umem + vkback share
  it in vkback-unix.so); `victory_hle::loud` is the PE twin. `VKB_STRICT=1` aborts on the first error with the line and
  a stack (unix: SIGKILL after 300 ms so vk.log gets the line; under Wine a SIGABRT may be turned into an exception the
  title catches, so abort() is not used there). Catalog: docs/tools.md "Rule-32 errors and strict mode".
- Audit of every clamp/default/zero/skip of title data: <scratch>/loudfail/inventory.md (about 330 rows: class 1 = 36,
  class 2 = 165, class 2c = 106, class 3 = 22, 44 suspects). About 90 sites now report; behaviour unchanged.
- Strict and counted gate runs: queued at hand-off time (<scratch>/loudfail/HANDOFF.md); their findings go here.

## Findings
- Suspect withdrawn: `CopyResourceX`/`CopyTextureRegionX`/`ListResetX` in live.rs are not dropped title copies;
  victory-gpu records them next to the plain call, which carries everything (frame decode.rs `Call::DispatchX` doc).
  What they add is one console `flags` word after the plain call's arguments (victory-gpu list.rs `reset_x`,
  `copy_resource_x`, `copy_texture_region_x`). 2026-12-04, 832f996 plus the decode of that word, house save, 120 s,
  RX 9070 XT: at least 262,144 ListResetX, 8,192 CopyResourceX and 8,192 CopyTextureRegionX calls, every one with
  flags 0 and the layout exact (CopyTextureRegionX records 124 bytes, nothing left over). The list stage now reports a
  nonzero value or another layout as a rule-32 error (`liststage.rs` `check_x_flags`); the boat and prison scenes
  and the Series S version are not measured yet.
- **CopyResourceX flags 0x10 (issue #77, 2026-12-07):** in the owner's prison play session (T95-owner-play-prison,
  build f9c04b3) every CopyResourceX with flags 0x10 was followed by "CopyResource onto itself" on the same id, and the
  two running totals were equal in all eight stats windows that list them (57, 63, 119, 142, 168, 224, 259, 264). The
  resource was the 2560x1440 `D32_SFLOAT_S8_UINT` depth buffer (with an R32_SFLOAT colour twin), once a frame, in
  bursts of ~56-63 frames; the first burst came as the opening prison cutscene handed control to the player (~112 s).
  Marvo's House/boat session (issue #77, build e56cde2): 40 hits, all CopyResourceX 0x10. The recorder passes the
  title's word through untouched. A copy with one resource on both sides moves no texel; the most likely console
  meaning is an in-place rebuild of the depth buffer's hidden metadata (Hi-Z) after compute wrote depth, which on
  Vulkan the driver keeps itself. The bit's name is not public. So exactly this shape (0x10, source = destination, a
  depth resource) is accepted as the note "depth copied onto itself with console flag 0x10: metadata rebuild in place,
  nothing to copy" (`vkback/src/copyx.rs`); every other nonzero CopyResourceX value stays the rule-32 error, now with
  both resources' size and format. That judgement is made when the list runs (`copyx.rs` `copy_x_flags`, called
  from `copy_resource`), not where the lists are staged. The list stage forwards a CopyResourceX to its list only when its flags are nonzero
  (flags 0 cost nothing); live.rs pairs it with the plain call after it ("console X call not followed by its plain
  call" if not). The Vulkan calls are unchanged (the self-copy was skipped before too). *Rule:* accept a console value
  only in the shape the evidence shows, never the bit in general.
- `frame::rd::u32_at`/`u64_at` returned 0 past the end of a title struct with no trace; every offset decoder inherited it.
  Now a rule-32 error ("title struct field read past its end").
- vkback's console sampler decode mirrors victory-gpu sampler.rs (address modes 1..=5 as D3D12's enum, anisotropy
  clamp(1,16)); the console's own encoding of those 27 words is not proven. Both now report values outside the range.
- XMemGetWorkingSetStatistics (xmem.rs) reports the whole process commit as the title's use (the code says 27 GB
  against 13.5 GB). The title made no call in the up-vk1m prison/boat runs (their log.txt has INFO lines, none
  "asks how much memory"), so it does not steer this title's streaming in those scenes.
- A `note` (rule 5) is not a rule-32 error: notes keep 8 sampled examples a window and never stop a run. Title-data
  repairs go through `fail`; our own policy fallbacks (VRAM budget, retries, CPU-staged landings) stay notes.
- First counted gates (n1, ca913eac1, prison / boat): the top kind, "mapping past the end of the address directory"
  (62k / 85k hits), was the audit's own false positive. Every hit sat in victory-hle's pool window (umem.rs
  `reserve_window`, deliberately above 2^41, log "page pool is umem's window=0x20000000000"): the HLE's own CPU path
  over pool pages (DirectStorage writes), never a title address, so no shader resolves it. Under VKB_STRICT=1 it
  aborted every run at boot. Fix: window views pass OP_POOL_VIEW a5 bit 0, umem `host_range` records the caller's own
  ranges, and only mappings outside them past the directory are reported. Lesson: before turning a silent clamp into
  an error, list who maps there (title vs our own address space).
- Real kinds left after that (n1 counts prison / boat): "address 0 handed to the GPU: root address (maintainer word 0x104)"
  4342 / 6484 (spilled ray-tracing-builder style programs, three pipelines, slot 1 / 3; the detail now says whether the
  title set 0 or the list never set the view); "buffer view not on 4 bytes over no title memory (null)" 1468 / 2015
  (stale words 0x9, 0x7, 0xd00000007 in view slots, nulled as before); single hits: unaligned view tail past its memory,
  view of a resource without an image, buffer view of an unknown buffer. None of the candidate small fixes (input slot
  > 15, rect list > 64, sampler encoding, cube-array layers) fired in prison or boat.
- n2 (merged head + window fix): all logged 0x104 hits were "set to 0 by the title" (slot 1 x24, slot 3 x8), none
  "never set". The title binds root view 0 itself; the console and the D3D12 path (linux/avatarmanz victory-gpu
  draw.rs host value) hand the program that 0 as is, so it is a rule-5 note now, and only "never set in this list"
  stays a rule-32 error. Strict runs aborted on it at present ~2000 before that.
- s3 then aborted on "buffer view not on 4 bytes over no title memory": n4 showed constant and shader views at
  0x7/0x9 (null base + first element), in the null page; the D3D12 path nulls them too (victory-gpu descriptor/host.rs
  `View::Constant`, shadow::find -> None). Below 0x10000 it is a note now; other unbacked addresses stay errors.
  memtimeline 2026-11-29 (memory-timeline.md): the remaining "over no title memory" aborts (0xd00000002/7/9,
  0xc00000004/6/9) are pages never mapped then, or mapped by the title a minute later: words with a zeroed low dword
  (title-crash.md), not a view made before its memory or after its free.
  Pattern for strict mode: each abort kind gets one bounded check against the D3D12 path and the console; when both
  give the same result as ours and nothing is guessed, it becomes a rule-5 note, otherwise it stays and is queued.

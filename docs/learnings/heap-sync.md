# Standalone heap sync (greenfield/heap-sync, 2026-11-27)

## Current state (2026-12-14): what the sync remembers is what it sent

- **The rule:** after an Execute, for each slot of a watched heap, the words vkback has are the ones the sync
  last saw, or the slot's page is still marked written (or kept as not read yet). So a slot the title stops writing is right after one more Execute (once its page can be read;
  one case is not covered, see issue #123 below).
  Tests: `descriptor/sync_tests.rs` (the events applied in order as vkback does, held against title memory).
- **Eight ways around it are closed,** each with a test. On the code before (e17b78f) six of the tests fail and the
  fourth way's does not (the page compare healed it already). The fifth way is open there too, but its test came
  later and was only seen failing on the first version of the fix. So was the second half of the seventh way's:

  | Way | Closed by |
  |---|---|
  | A call's own sending was unknown to the sync: a record put back after it looked unchanged | `SentSlots::send` marks the slot, the next look at its page sends it again |
  | The record was read once to compare and once more to send | `Copied::read`: one read, remembered and sent |
  | A watch query without an answer read as "nothing written" | `Tracked::take` gives `None`: the whole heap is read |
  | A sync's older words go out after a call's newer ones | the mark again; healed by the page compare before, for a view only |
  | The same where the newer write leaves no view: the resend was skipped as "no view, none sent" | a marked slot is sent whatever it holds |
  | Two Executes at once: waiting slots taken and written in two steps | one step (`record_call`) |
  | A page whose write was taken but that could not be read was forgotten, and so was all after it on its 64 KiB watch page | it alone (4 KiB) is kept and tried every round; the pages beside it are read |
  | A second Execute went out without what the first one's sync had found | the records are held from asking to handing on |

- **Wrong assumption:** "the sync heals whatever a call did, because the call's write marks the page". It heals
  only what differs from the words last *seen*, and those were not the words last *sent*.
- **Not known:** whether any of the eight shows in the game. No run tells yet.
- **A page that stays away costs a fault in every round.** It is not dropped when the title takes it away for good:
  given back, it holds zeros, and no write marks it. Whether the title does this to a heap in use is not known; the
  frame line "the heaps' records that could not be read" counts the pages (no line: none).
- **Who sends a marked slot again:** the sync's look at its page, under the same lock as the compare
  (`SentSlots::look`). A mark on a page no look comes by waits, and may: nothing was written there since the last
  look, so what the call read and sent are the words that look remembered. (A record the title copies onto itself
  writes nothing, `VICTORY_SAME_RECORDS`.) First the submitting thread sent all marked slots: at most 4,400 a frame and
  0.25 ms in the city, 6,635 and 0.33 in the prison, 5,102 and 0.34 on the boat (2026-12-14, ba5b100).
- **Not covered (issue #123):** a page the title takes away and gives back between two syncs, with nothing else
  written on it. It holds zeros then, no write marks it, and vkback keeps the views it had.
- **Not covered, older than this (issue #118):** a heap made or released while another thread submits (its slots can go out before
  vkback knows the heap), and a heap made where a released one was: vkback keeps the old heap's entries in
  `slot_cache` and the descriptor buffers.
- **Not covered, older than this, none seen:** two live shader-visible heaps over the same memory. A call's slot is
  sent and marked for the first of them only (`descriptor::mirror`).

## Whose words a slot shows (2026-12-14, vkback `live/slots.rs`)

- **The rule:** a slot shows what title memory held at the Execute, as the console's GPU reads the slot while the list
  runs. The Execute's index slots bring that; a list's record of the slot was read before, while the list was
  recorded. So a list's record that differs from the words an Execute brought is left out (`Live::older_record`); its
  read counts as one of the words the slot has.
- **Wrong before:** the record was written over them. The title fills the sun's table (DIRLUT) null first, then the
  view; a list that read the table in between put the null back after the sync had brought the view. Recorded at all
  five sun losses of 2026-12-06, at none of 95 other presents. That this is all of the sun loss on today's code is
  **not shown yet**.
- **The title's null is a view record** that names no resource (`vVIE 4 1`), not an empty slot: "resolves to no view"
  does not find it.
- **Only in a heap the sync covers, and only while it is the one view heap:** its creation says so (victory-gpu
  `create_heap` notes the start of a placed heap that has a write watch; frame `Kind::DescriptorHeap::synced`).
  Elsewhere lists' records are written as they come.
- **Not with two view heaps:** they share the descriptors by index, so a write to the other heap's slot changes what a
  slot shows while its entry stays. Whether the title ever has two is not known: noted as "more than one
  shader-visible view heap at once", and the frame line below says whether the rule holds.
- **The Execute's words can be behind title memory:** a page that could not be read is read at a later round, and a
  marked slot goes out with the next Execute (above). Until then the rule leaves a list's newer record out too. The
  frame line "the heaps' records that could not be read" shows whether the first happens.
- **Not an Execute's words**, so a list's record is written over them: what `retry_slot_reads` reads (title memory at the
  replay), words a list brought, a slot the backend took out of the cache, and words that resolve to nothing because
  of the view table (a stale generation, past the table, a bad shape).
- **Such words make the slot null** (2026-12-14). Past the table and a bad shape used to leave the old view on, with no
  words in live's cache, which reads as "null already": the title's next zeros were a hit and the old view stayed.
- **Two view heaps, one released again:** the marks go (the heap the rule holds for is another), the words stay in the
  cache. A slot the other heap wrote meanwhile shows that write until the title writes the slot with other words. So it
  was before the rule too.
- **After a retry a slot is open to older records** until an Execute brings it again: what was read at the replay may be
  later than the Execute, and the title need not write the slot again. As before the rule.
- **A refused slot** (no room for its texture) keeps the Execute's words in the cache and is null: an older record no
  longer fills it until there is room.
- Counted on the frame line "list records older than their Execute's words".

## State of 2026-11-27

- Known: in standalone the HostHeap is never made (the standalone bind returns before asking
  for it), so `heap.host` stays unset and victory-gpu sent vkback only slots a table read names.
  The older reading `heap.host == Some(None)` (geometry.md round 4) is wrong; this file is the
  correction.
- Fix on greenfield/heap-sync, not in greenfield/main yet: victory-gpu 9d3dfbff + 017ac677
  (send-on-write through `SentSlots`), vkback 314de0af, 4c096e5d, f5815f81. It replaces the
  geometry branch's stopgaps 55b679bf / 85a6021f (removed in 072fe7c4 on
  greenfield/heap-sync-test).
- Open: hs8 (f5815f81 + main fa6d7eac, stopgaps removed) decides whether vk50's picture comes
  back without the stopgaps. Further open points at the end.

## The bug (measured)

- Standalone (`VICTORY_VKBACK=2`), victory-gpu sent vkback only the heap slots that a list call's
  table read names. Slots that only a heap index names never arrived: the culling's 17 (182 MB
  instance buffer), 32, 9968, 9969 (geometry vk44/vk46/vk47).
- Cause, corrected: not `heap.host == Some(None)`. The host D3D12 device **is** made standalone
  ("host D3D12 device ready" in vk47; the "no host D3D12 device" text is the `VICTORY_VKBACK=2`
  mode banner). The HostHeap is made by the first draw that binds the heap (`Heap::host`), and
  the standalone binding never asks for it (`draw.rs` `bind` returns after `standalone_reads`).
  So `heap.host` stayed **unset**: `descriptor::mirror` queued every creation in
  `Heap::pending` without end (unbounded growth), and `sync_heaps` skipped every heap
  (`heap.host.get()` None), so its standalone `resend` code never ran.

## The fix

(*Superseded 2026-12-14:* `Sink` and the host heap are gone, `SentSlots` is the only receiver; the read, the
compare and the sending are one step, see the current state.)

- victory-gpu 9d3dfbff: a shader-visible heap made standalone gets `descriptor::sent::SentSlots`
  at creation (records last seen, `host::Copied`; a bit per slot "last sent held a view";
  striped locks so the last words read are the last sent). `mirror` sends there at once (as
  `HostHeap::mirror` sends: views, and once more for a slot whose view went); `sync_heaps` takes
  a heap through `Sink` (HostHeap or SentSlots). A placed heap's first round reads it whole.
  017ac677: counted on the standalone frame line (`sync_line` ran only from the host frame line).
- vkback 314de0af: descriptor heaps are made in the backend at their creation event, not at
  first bind (hs1/hs2: 51 creations refused as "view slot outside the CBV/SRV/UAV heap", and
  their words still cached in `slot_cache`, so never written). Refused slot writes go to
  `uncache`; a sampler past the backend's 2048 is a note now (was silent).
- vkback 4c096e5d: slots refused for want of texture room are written again from title memory
  at the next Execute (`retry_slots`). Before, they waited for victory-gpu to resend them,
  which the old standalone resend did at every Execute; with send-on-write they stayed null
  (hs4 lost the grass and the tree line that hs3 drew).
- Stopgaps 55b679bf / 85a6021f (vkback whole-heap reads at bind) removed in 072fe7c4 on
  greenfield/heap-sync-test (they live on greenfield/geometry).

- vkback f5815f81: only shader-visible heaps own descriptor-buffer slots. With 314de0af every
  heap (dozens of CPU-only staging heaps) entered view_heaps; all share the descriptor buffers'
  index space, so staging-heap slot writes landed on the bound heap's same index: hs3/hs4 drew
  vk41's culled picture (no room, no character) while vk50's binaries at the same timing (hs5)
  drew the room. Bindless 17/9968/9969 were identical on the GPU in hs4 and hs5 (VKB_GPUCMP).

## Numbers

| run | build | result |
|---|---|---|
| hs1 | 9d3dfbff + geometry (stopgaps as counters) | first bind 45/96 not sent; 51 "outside heap" refusals; 30 s world |
| hs3 | + 017ac677, 314de0af | 0 outside-heap; probe 17/32/9968/9969 all `cached true`; first bind 45/96 "not sent" = the 45 records vkback resolves as not a view (stale views, `slot is not a view` 45 at that point, also in vk47) |
| hs4 | hs3 with stopgaps removed | probe all four cached true; grass/tree line gone vs hs3 (87,782 VRAM-budget refusals never retried) |
| hs5 | vk50 binaries, same timing | room + character drawn; 5.0 fps, 596 ms preparing |
| hs6 | hs4 + 4c096e5d | textured tiles back in a rectangle; still culled (staging-heap bug); 4.5 fps, 316 ms preparing |
| hs8 | f5815f81 + main fa6d7eac, stopgaps removed | queued at hand-off |

- In the world victory-gpu sends ~42-66k view slots and 14-20k nulls per frame (the title's frame
  allocator heap: table records copied in as bytes, then overwritten), 0.1-0.35 ms of sync per
  frame on the submitting thread.
- World fps (PE frame line, 3.5 min of world, trace at world+~205 s): vk50 4.1 mean / 782 ms
  preparing; hs3 5.1 / 551; hs4 5.4 / 311.
- The rescan counter of 85a6021f ("slots changed") is not a clean "unsent" measure: it counts
  every slot not in `slot_cache` (not-a-view slots, refused textures, churn written after the
  last Execute). hs3: 44k per rescan vs vk50 62k.

## Open

- hs8 decides whether f5815f81 brings back vk50's picture without the stopgaps.
- Several shader-visible view heaps share one index space (pre-existing). (*Superseded 2026-12-14:* "vkback never
  removes released heaps from `heaps`/`view_heaps`". It does, in `destroy_object`; what stays is in the current state.)
- Grass inside a rectangle only (hs3): a separate culling or streaming effect, not looked into.
- (*Done:* `VKB_PROBE_SLOTS` is gone.)
- Non-placed shader-visible heaps have no write watch on either path: raw title writes into them
  would go unseen (none seen; creations and copies are sent).

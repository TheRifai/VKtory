# vkback-fix-1: the audit's three "bug now" findings (A0, A1, A2), 2026-11-28

Branch `greenfield/vkback-fix-1` (worktree <checkout>, tip 0b79e3ee) on greenfield/main 3feb65cf. Runs and
logs: <scratch>/vkback-fix-1/ (HANDOFF.md there). The audit: <scratch>/audit/vkback.md.

## Current state

- **A0, A1, A2 fixed, each its own commit; not merged** (the maintainer merges after the maintainer validates the picture).
  `cargo test -p vkback`: 92 unit and 5 policy tests pass.
- **A0 measured before and after on the boat:** before the fix 619 descriptor jobs and 4,282 descriptor byte writes
  ran on the renderer while the helper thread still had a batch (b0, 2885 presents in 135 world s, all of them in
  lists); 0 in every run after (b1-b4, p1, p2, the perf runs).
- **Not shown: that these fixes cure the purple leaves or the pale face.** No run reaches those views (the camera
  has to turn; scripted input is the roadmap). What the counters say is below; the maintainer's validation decides.
- Deck and cell shots pass the picture gate against main's *proposed* references (not approved yet): prison crops
  within 0.04 stops, tile SSIM 0.96 (p1; 0.82 in p2, where the control hint and a moving shadow are in the shot);
  boat within 0.06 stops, SSIM 0.76-0.79 (the before-run on main: 0.69).
- **Frame rate, boat ABBA** (no shots, build lock held, GTT budget 15.65 GB in all four, m1-m4): main 21.86 and
  22.33 fps, branch 21.07 and 21.53 fps over the whole run (-3.6 %; both branch runs below both main runs, spread
  within a build 0.5 fps; this number mixes 30 fps scripted scenes with the drive). Last ten 5 s windows (the
  drive): main 20.5 and 21.7, branch 21.3 and 21.4. *Inconclusive* for the whole-run difference: two runs each and
  its cause is not measured (refills done and GPU fill time are equal; the helper thread makes 17.5 s of descriptor
  bytes against 15.2 s, off the renderer). **Prison, settled** (STABLE_STOP, one pair m5/m6): last four 5 s windows
  main 17.1 17.5 17.6 17.6, branch 16.9 17.8 17.6 17.8: equal; the first streaming window after the load is lower
  on the branch (13.0 against 14.5 fps; one pair, *inconclusive*). No device loss in any of the thirteen runs.

## A0: descriptor writes overtook the helper's batch

- descjob's rule was "once a batch is with the helper, later writes are collected behind it". It held from
  `aside_begin` to the submission at the Execute's end. A **setup flush inside an Execute** (fill ring, upload ring
  or the setup job full: `gpu_fill_prepare`, `upload_info`, `gpu_fill_submit`, i.e. while textures stream in) also
  went through `flush_held -> aside_send(false)`, which turned collecting off; nothing turned it on again. The
  rest of the Execute's slot writes then went straight into the mapped descriptor buffers and the helper wrote its
  older bytes over them afterwards.
- Result of a lost race: the slot shows the older view while `shown`, `slot_img` and live's slot cache say the newer
  one (or null). The older view's image can be retired and its arena memory reused under the slot: wrong texture or
  colour noise, and the fault class of device-loss.md.
- **Fix: collecting goes off only at a join.** `aside_send` sends what is collected and leaves collecting on, so
  everything after the first hand-off is one ordered stream (also what is written between Executes, which raced the
  Execute's last batch the same way). The `more` argument is gone.
- **Reference:** victory-gpu's sync thread and recording threads each make a host slot from the title's record as it
  is at that moment, under the slot's lock (`HostHeap::mirror`, descriptor/host.rs:3131, `made.lock(index)` 3170):
  the last writer writes the newest, no order rule needed. vkback's jobs carry bytes made earlier, so order is all
  it has. Joining the helper before each direct write would also be right, but puts the helper's ~2.3 ms back on
  the renderer in the Executes that stream.
- The two counters stay as the rule's check ("descriptor job run / bytes written on the renderer while a helper
  batch is in flight (order lost)"): they can only count if something turns collecting off without a join.
- A one-shot on the renderer (`one_shot_timed`, `d.one_shot`) does not wait for the helper's round. None of them
  reads the title's descriptor slots (copies, fills, readbacks, query resets: checked by reading every caller); a
  future one that does must join first.

## A1: refused refills

- **What the counters show (new):** at the end of a run a third to two fifths of the watched textures cannot be
  refilled because part of their memory is not umem's: **13,422 of 40,144 in the cell** (p1), 8,933 of 26,071 and
  11,808 of 29,010 on the boat (b3, m2). The title holds a prefix of the chain (`+0x60000 of 0x160000`) or nothing
  (`+0x0 of 0x3000`).
- Refusals are not all permanent: **60,783 refills worked after one or more refusals** in the boat run b3 (23,415
  in the prison run p1). Before the fix those waited for a write report that matched, which a pool-window write after
  a remapping did not.
- **First fills refused were lost for good:** such a texture got no key and no watch and stayed cleared. 78-90 of
  them per boat run and 36 in the cell are now filled at a retry ("texture filled at a retry of its first fill").
  A cleared albedo is a candidate for the pale face; not shown (see above).
- Fix: `fill::Prepared::{Yes, Never, NotNow(held ranges)}`; `TexWatch::refused/filled/tick` with backoff.rs
  (tried again after 1, 2, 4 ... 64 presents; at most one try a present however often the memory is reported
  written); the watch's backing ranges follow the mapping on a refusal too (`TitleMemory::backing_held`); key
  `GPU_UNFILLED` and `tex_filled()` for a first fill that is still owed; the contents hash is stored only after the
  upload worked; every error has its own count.
- **Cost of the retries:** ~12.7 thousand prepares per 5 s in the settled boat (was ~130), 0.7 us each:
  "tex: refresh dirty" 34 ms per 5 s against 18 ms. Not a frame-rate matter by itself.
- **Open, the real fix (audit A1 "better", structural):** fill the levels the title holds instead of refusing the
  whole texture. As long as that is missing, a texture whose memory is partly gone keeps the contents of its last
  full fill, whatever the title writes into the part it holds. The retry only catches the moment the whole range is
  there again.
- Open: `hold_lower` goes back to the levels a texture held when the fill of more levels is refused, and fills the
  lower ones only when a view starting lower is written anew (not seen in the logs read).
- Reference: none to mirror. victory-gpu detiles on the CPU from the title's bytes when a page was written
  (texture.rs); it has no fill that depends on a GPU mapping being whole.

## A2: slots nulled on a failure kept their cached words

- live caches a slot's words before `write_view` and skips every later read of the same words. Twelve exits of
  `write_slot` nulled the slot and left the words cached. Now every exit returns `slotwrite::Exit` (Written /
  Final(reason) / Retry / Uncached / Own(mechanism)), and a test walks the 29 returns in the file's text.
- `Exit::Retry` keeps the words cached until the retry is due and uncaches then (`take_retry_slots`; live empties
  `uncache` before it reads the retries). Uncached at once, every read of the slot (each draw's table) would be a
  failed write again (the churn the room refusals had in tex-r25: 3 million writes, residency.rs).
- **How often on the boat (b3):** 9 retried exits (one slot six times: "view starts below its image's first
  level", which was counted as "view dimension not supported" before), 3 slots written at a retry. Rare there; the
  class matters where images fail to be made (memory pressure), which these runs did not have.
- **Superseded placed textures:** `supersede_placed` now hands the slots it nulls to live, which forgets their words
  and remembers them (`stale_words`). The same words read by a list (a draw's table) make the texture again; at an
  Execute's index slots they stay null. That is victory-gpu's split: `unmake` resets `quick`/`made`
  (host.rs:2456-2472) so the next `mirror` makes the slot, but a record read at the heap sync only waits for its
  texture's first use (`waiting_texture`, 3196-3204). b3: 3,840 index-slot reads of superseded words left null (the
  stale entries of a slot ring; made eagerly, each would have superseded the texture that replaced it), supersedes
  92,175 against 88,249-96,948 without the change: no ping-pong.
  - *2026-12-14 (issue #128, read in the code, seen in no run):* the zeros of a slot the title empties are a hit in
    live's cache, so the old words stayed remembered, and the same texture written there again was left null until a
    list read it. Now an Execute's zeros end the memory (`live/stalewords.rs`). Not a list's: its record is older
    than its Execute. Not the retry pass's: it reads title memory ahead of the Executes still to come.
- **Draws do read superseded slots with their old words:** 4,045-4,221 such list reads in a boat run (m2, b4) and
  3,315 in a prison run (p2), each written again now. Before the fix each of them was a cache hit on a null slot: a draw
  sampling nothing. Whether that was visible (and where) is not shown.
- Deviation left open: victory-gpu also makes index-read records after `COPIED_GRACE` frames (`copied_before`).
  Not ported: a superseded view that only shaders pick by index stays null until its words change (as before).
- Open, same class: a buffer view over memory that is not committed is nulled by `write_buffer` or by the helper's
  job and keeps its words (the job's result is not known on the renderer). `hold_lower`'s slots in another heap
  keep their words (audit A6: which heap a slot index belongs to is not kept).

## What to do differently

- A rule that a thread hand-off keeps ("in order behind the batch") needs one place where it is enforced and a
  counter for writes that go around it. The counter took ten lines and one run; the helper thread (perf-8,
  d7056876) and the setup jobs on the submission thread (8b2088f5) were each right alone and met in `flush_held`.
- `unwrap_or(false)` on a fallible prepare hid two different refusals and an error behind one value (audit P3).
- After a fix of one exit of a function, walk the other exits in the same commit (rule 21): the hold_new fix left
  twelve.

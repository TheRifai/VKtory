# Slot reads: where the pass's time goes (2026-12-03)

Follow-up to `cpu-perf-1.md` and `vkback-live-cpu.md`: what live's slot-read pass costs after
PR #48 (not-a-view words cached) and PR #143 (flat primary table), measured on the house scene
(RX 9070 XT, fork main 832f996 + PR #5 `c5b0933`, save `house`, 150 s runs, warm store).

## The pass is real work, not a cache problem

Per present (~245k slot reads at Execute, house): the pass is 12.1-12.2 ms measured three ways
that agree: the pf label (12.09/12.23 ms across three runs), perf (542k samples, whole-run
capture at 500 Hz over all threads: `slot_reads` = 1.86 % of all CPU samples ≈ 30 % of the
renderer thread's wall time), and arithmetic. Per lookup that is ~50 ns.

What the pass's time is made of (perf self-time, `vkback-live`, no call chains — precise_ip is
unsupported on AMD Zen, so the report is symbol-level):

- 51 % `<vkback::live::Live>::slot_reads` — the loop plus everything inlined into it: the
  `Paged` flat-table lookups (all hits go through the primary flat path; the paged path had
  **0 hits** in a full run), the words compare, `held_read` (one empty-set check), the resolve
  and the not-a-view write path.
- 16 % `umem::lookup::Lookup::get_or_gap` — title-memory VA lookups under buffer-view writes.
- 15 % `__memmove_avx_unaligned_erms` — descriptor blob copies (`queue_desc`).
- 18 % the rest (`decode_call` etc.).

## What we tried and what it showed

1. **The TASKS "fix shape" is done.** `docs/TASKS.md` "Renderer CPU: index slots" said
   ~11.5k "not a view" slots re-resolve every frame because only resolved slots are cached.
   PR #48 (8a07dbe) already caches NotAView by words. The fresh split (diagnostic counters):
   of the misses, stale/beyond/bad-shape are ~20 k per 150 s run with **repeat ≈ 0** —
   their words change every time — and not-a-view misses (47.6 M house / 30.5 M prison per
   run, ~8 % of all reads) are **word churn**: cache-entry removals (supersede/uncache,
   53 k/109 k per run) are ~1000x below the miss counts, so the words genuinely change
   between reads. A words-keyed resolution cache cannot hit them.
2. **Skipping the identical null rewrite measured no gain.** A `FLAG_NULL` per slot skipped
   3.7 M (house) / 4.5 M (prison) null writes per run — `slot_reads at Execute` stayed
   12.23/9.11 ms against 12.09/9.51 baseline, and the helper thread's descriptor-bytes label
   did not move either. The flags showed only ~7 % of not-a-view writes land on an
   already-null slot: these slots flip between view and null words every frame, so the flag
   rarely sticks. The skip is correct but buys nothing; dropped (rule 24).
3. **Extending the flat table is moot**: the paged lookup path is already unused (0 hits).
4. **Software prefetch of the flat table lines** (12 slots ahead, the batches ascend in
   address): 12.15 ms against 12.09 baseline — no change. The lookups are not the
   serialising DRAM-latency chain the prefetch targets; the pass's cost is the per-write
   work spread across the loop.

## Where this leaves the item

The slot pass is ~half the renderer thread in the house scene and its cost is legitimate
work: ~19k slots a present genuinely change words (the title's own churn) and each needs
resolve + descriptor write; ~226k more are cache hits at ~40 ns. There is no caching lever
left. The remaining levers are structural, on the write side (fewer or cheaper descriptor
writes: shared pre-built null blobs, batched descjobs, the one-descriptor-heap endgame of
issue #57) or on the read count itself (the title-side sync, TASKS "Descriptor heap as one
array": the same rewrites cost ~13 ms on the title's submitting thread — one array takes
out both halves).

Tools note: perf on this host runs user-space-only (`perf_event_paranoid 2`) via a copy of a
distrobox's perf binary with its libs (`scratch/perf-dist/`); `--call-graph fp` must be
probed and dropped (AMD precise_ip), and SELinux enforcing denies cross-process attach, so
perf wraps the whole launch (`scratch/ab/perf-run.sh`).

# Shader databases: SQLite in place of a file per shader (shader-db agent, 2026-11-28)

Branch greenfield/shader-db (off greenfield/main 5ff3ba65), worktree <checkout>.
Runs, logs and the hand-off under <scratch>/shader-db/ (handoff.md).
Code: greenfield/vkback/src/shaderdb.rs (the SQLite layer, the writer thread), shader/tools.rs (`Tools`, `Mem`),
shaderstore.rs (the store, the start read), warm.rs, bin/vk-store.rs.

## Current state

- **Why**: the scratch dir held about 20 million files. Every run folder got `vk/shader-cache/<key>/` (~12,000 hard
  links into the store) and `vk/containers/` (thousands more); the store itself was a file per container, state and
  translation: 221,831 files on 2026-11-28 (19,112 containers, 22,290 states, 180,429 in `cache/` for 15 keys).
  Deletes and backups crawled. Maintainer decision: one SQLite file per translator key, runs read the store directly.
- **Layout**, all under the store (`VKB_SHADER_STORE`, `~/.local/share/victory/shader-store`, already excluded from
  the backup):
  - `source.sqlite`: `containers` (the list: stage, hash, length) and `container_code` (the bytes), `states`,
    `pipelines` (was `pipelines.jsonl`), `wanted` (was `shaders.txt`). Independent of any translator. 221 MB.
  - **A state's name** is the hash of its blob with the padding cleared (`shaderstore::clean_state`,
    `frame::gfx::clear_padding`): 3 bytes after each target's write mask and 2 after the stencil masks, which the title
    leaves as its stack had them. Builds from before 2026-12-14 hashed the blob as it came, so one state got a
    row for each padding it came with: 5,369,267 rows (2.9 GB) for 1,580 states, 9,909 pipeline lines for 5,354
    pipelines (22,290 rows on 2026-11-28). How much a run adds varies: a 30-minute city run on 2026-12-14 added 145.
    Such rows stay readable: the start read looks up only the states the pipeline lines name and takes each pipeline once
    (`shaderstore::recorded`). An old build on the same store goes on adding its names; nothing is lost either way.
  - `db/tr-<key>.sqlite`: one per translator key (`shader::cache_folder`, unchanged, audit A24): `shaders` (the
    interface: meta and SPIR-V length, by hash and push base), `spirv` (the code), `dxil`, `rectgs`. 932 MB for
    3,819 shaders (693 MB SPIR-V, the largest 1.4 MB;
    229 MB DXIL; 1.5 MB meta). Derived data: delete a file and it is translated again.
  - The pipeline warm-up list (warm.rs) has no file any more (`~/.cache/victory/vkback/warm-<fp>.txt` before): it
    is the store's `pipelines` table, see below.
  - `db/tmp/<pid>-<n>-*/`: scratch for translate-dir and dxil-probe while they run (they are processes that read
    and write files). Each call removes its folder; a killed run's are swept at the next start.
  - A SQLite file has `-wal` and `-shm` beside it while it is in use, and after a killed run until the next open.
  - Without a store (`VKB_SHADER_STORE=0`): `<run>/vk/shader-db/tr-<key>.sqlite`, containers in memory only.
- **A run folder holds no shader files**: d1 (prison, gate) had 39 files and an empty `vk/`; the same run with
  main's build (d0) had 31,124 files (11,979 in `vk/shader-cache`, 19,111 in `vk/containers`).
- **Threads** (rule 31; shaderdb.rs's module text is the reference):
  - renderer, title threads, submission, present: no file or database access for shaders. The renderer asks
    in-memory tables (`shader::Mem`): `Tools::ready`, `container_written`, `rect_ready`.
  - `vkback-xlate<i>`: the start read (`shaderstore::read_start`), each lookup memory cannot answer
    (`Tools::obtain`), container and DXIL reads, rectangle geometry stages, the tools' scratch files.
  - `vkback-pipe<i>`: the SPIR-V of the pipeline being made (`Tools::code`), where the cache file was read before.
  - `vkback-shaderdb`: every write. Producers push and go on; above 256 MB waiting a write is dropped and counted.
  - `vkback-containers`: hashes containers, touches no file.
- Runs d1-d4 and the two baselines: <scratch>/shader-db/handoff.md has the table.
- **vk.log lines to check a run by**: `shader db <file>: N interfaces read at the start, L looked up, M shaders
  translated in this run; makers read SPIR-V D from the database, C from memory; not written yet ..; writes W
  written, .. dropped, .. lost` (every report), and at the start `shader store ..: .. queued for the warm-up, ..
  containers ..; shader db ..: N translations' interfaces read; read in X s on a translation thread`.
  d1: 3,819 interfaces in 0.69 s, 0 looked up, 0 translated, 9,731 SPIR-V reads from the database, 5,323 writes,
  0 dropped, 0 lost, store warm-up 3,515 of 3,515 made.
- **Tools**: `vk-store warm` (into the key's database; nothing linked; 1 s when the key is filled, 179 s cold at nice 19 beside a game run, 70 s for the old tool on a quieter machine),
  `vk-store import [<cache folder>.. | -]` (the old files into the databases, repeatable, the files stay),
  `vk-store stat [--check]`, `vk-store seed <dir>..`, `vk-store compact <source.sqlite> <new file>` (every container and
  wanted shader, each state and pipeline once, into a new file, checked against the old one, which it opens to read
  only; to use it: no game and no vk-store running, move the old file with its `-wal` and `-shm` away, the new one in). `<scratch>/shader-db/compare.py a.sqlite b.sqlite` compares
  two translations databases byte for byte.
- **The tool must be of the run's build.** `int/store-warm.sh` takes `vk-store` beside `VKB_TRANSLATE_DIR` (the
  bin folder), else the old `int/vk-store`. An old tool with a new `.so` fills folders nothing reads and the run
  translates everything itself (vk.log: `0 interfaces read`); `verify/run2.sh` prints a warning then and writes
  `files.txt`.

## Decisions and why

- **Containers in a database of their own, not per translator and not left as files.** Files were the 40,000
  inodes; a copy per translator key would duplicate the one thing a translator does not change (rule 3).
  `source.sqlite` is what only a game run can bring back, the `db/` files are deletable.
- **SPIR-V is read on the pipeline maker's thread, not on the translation threads** (maintainer's OK). Through
  the translation pool a maker would wait behind translations of 0.1-1 s; read ahead, the SPIR-V of every queued
  pipeline would sit in memory (the store's warm-up queues all 3,515 at once; all SPIR-V is ~600 MB).
- **The renderer does not look into the database at all.** One translation thread reads every interface row at
  the start (0.69 s for 3,819) into memory; a shader memory does not know is a job (`Tools::obtain`: database,
  else translate). That also removed the renderer's old file reads: two `stat`s per shader per pipeline look, the
  meta file and the vertex shader's container per pipeline build, the rectangle stage's `stat`, the store's
  pipelines and states and the warm list at its start, the appends to `pipelines.jsonl` and the warm list at
  presents. The vertex input signature is kept in the meta (`vs_inputs`) for that.
- **What a run still needs of an unwritten row stays in memory** (`Mem.code`, `Mem.containers`) until the writer
  has committed it, also when the write was dropped: a translation finished a moment ago can be made into a
  pipeline before its row exists.
- **No mmap.** `mmap_size=0`; pages are read with `pread`. SQLite's one mapping is the WAL index (`-shm`), touched
  only by threads that use a connection. This deviates from the D3D12 path on purpose: victory-gpu
  `pipeline/library.rs` maps its library file (run 60: 1,352 MB of process memory otherwise); the maintainer's rule 31
  forbids mapped data a hot thread reads, and here no hot thread reads the cache at all.
- **WAL, `synchronous=NORMAL`, `BEGIN IMMEDIATE`, 10 s busy timeout, `INSERT OR IGNORE`.** Readers never wait for
  a writer; writers take turns; two processes translating one shader write the same bytes. A process killed in a
  transaction leaves uncommitted WAL frames the next reader ignores. A power cut can lose the last transactions,
  not the file.
- **The warm-up list is the store's record of pipelines, not a list of its own.** A warm key is made of the
  shaders' stages and container hashes and the graphics state, exactly what the store records per pipeline; the
  start read makes `warm::key_of` each recorded pipeline. The old list was per translator build and device
  although the key depends on neither, so every translator change emptied it and the first run made each
  pipeline at its first draw. A first version of this branch kept the list as a table of the translator's
  database and showed that cost: d1 started with 0 known keys and had 18 pipeline stalls (1.6 s, 37 presents
  with the "Compiling shaders" line) where main's build with its filled list (d0, 3,371 known) had 4 (0.0 s).
  With the keys from the store, d2 started with 3,370 known keys (main's file had 3,371) and had 6 stalls
  (1.9 s); main's run of the same minute (d0b) had 5 (2.2 s).
- **Rectangle geometry stages are kept now** (`rectgs`, 259 rows after one prison run). The store's old cache
  never held them: each run folder made its own, a rect-gs and a dxil-probe process each.

## Measurements (correctness and counts; no performance verdict was asked for, the PC was busy)

- **Translation output unchanged**: the file cache of key tr-47f1b8228110a40e imported (`vk-store import`)
  against the same 3,819 shaders translated through the database path into an empty store (`vk-store warm`,
  179 s at nice 19 beside a game run): `compare.py` says SAME, 3,819 `shaders` rows (meta + SPIR-V) and 3,819
  `dxil` rows byte for byte (<scratch>/shader-db/compare-import-vs-warm.txt).
- **Import**: 19,112 containers + 20,736 states + 3,511 pipelines + 3,715 wanted in 130 s, 3,819 translations
  (925 MB of files) in 197 s, on a disk busy with a mass delete; integrity check ok.
- **Picture**: d2 (shader-db) against d0b (main's build, the same minute, same translate-dir and PE): gate PASS,
  crops within 0.14 stops, histogram 0.001, SSIM mean 0.97, EV equal; the final build (d4, 837e134b) PASS too (crops within 0.01 stops, histogram 0.001, SSIM 0.96). The gate has no
  approved prison/cell reference (NO EVIDENCE on its own): `GATE_REFS=<dir of gate.py propose of main's run>`.
  The first baseline (d0) had missed the cutscene skip (subtitle on screen, another pose: 2.3 stops on the
  shirt crop) and was no reference; look at the shots before reading a gate FAIL as a regression.
- **Start read**: 0.69 s with the file in the page cache (d1), 18.97 s cold on a busy disk before the tables
  were split (d2), 11.48 s after (d4: cold again, the disk at 100 % util under the mass delete, load 15.8; about 24 MB).
  Nothing waits for it, but measure it on a quiet disk. The start read's queries on a cold page cache (coldread.py, while a game
  ran and the mass delete went on): interfaces 15.2 MB read -> 1.0 MB, container list 190.5 MB -> 2.6 MB,
  states 16.8 MB (one pass instead of a lookup per pipeline), pipelines 2.4 MB, rectangle stages 0.8 MB.
  *Superseded 2026-12-14:* one pass was cheaper for 21,731 states; for 5,369,267 it was most of the start read. Now a
  lookup per state a pipeline names:

  | Start read, outside the game (release, median of 3) | time, files cached | time, files not cached | peak memory |
  |---|---|---|---|
  | one pass over `states`, 5,369,412 rows | 1.56 s | 2.16 s | 3,600 MB |
  | lookup per named state, the same store | 0.06 s | 0.87 s | 28 MB |
  | lookup per named state, compacted store | 0.04 s | 0.15 s | 24 MB |

  In the game the first one took 3.3 s (vk.log, 2026-12-14). `vk-store compact` made 208.6 MB of 3,494.6 MB in 8.7 s:
  19,166 containers, 1,580 states, 5,354 pipelines; both stores gave the warm-up the same 5,354 pipelines.
- **Unit tests** (`cargo test -p vkback --lib -- shaderdb:: shader:: shaderstore:: xlate:: warm:: pipejob::
  pipewait::`: 29 pass; `--test policy`: 5 pass):
  two processes and a writer thread writing one file with rows in common while a reader reads; a writer killed
  inside a 13 MB transaction (its pages already in the WAL) and six more killed at arbitrary moments while
  committing: the file opens, `PRAGMA integrity_check` is ok, every acknowledged transaction is there, none in
  part; a writer held up by another process's lock: 200 pushes return in under 2 s, the overflow is dropped and
  counted.

## Pitfalls found

- **A struct copied whole carries its padding.** victory-gpu wrote `D3D12_BLEND_DESC` and `D3D12_DEPTH_STENCIL_DESC`
  as raw bytes, stack leftovers in the padding included (reading them is undefined behaviour in Rust as well), and
  the store named states by those bytes. The run logs showed the start read growing from 0.23 s (2026-12-02) to
  3.3 s (2026-12-14) and nobody looked: a count that should settle (here `states`) and keeps growing is a
  bug. What is hashed or compared as bytes is written field by field (`host.rs` `put_blend`, `put_depth`; `Packed`
  marks the types that may be copied whole).
- **A finite read loop can finish before any writer commits.** On WSL2, the concurrent-writer test
  failed at its reader assertion even though every row passed the final integrity check. Child A now
  holds its second transaction open until the reader verifies that its first row is visible and its
  second row is hidden. Both child processes and the writer thread still finish the shared workload.
- **A table with large blobs in its rows is slow to list**, even when the query asks for no blob: its rows are
  spread over the whole file. `length(blob)` spares the copy of the value but the scan still read all 190 MB of
  the container table (15 MB of the 932 MB translations); `substr(blob, 1, 4)` loads the whole value; `substr`
  of an empty blob is NULL. What a start read lists goes into a small table of its own (`WITHOUT ROWID`) beside
  the table with the bytes, written in the same transaction. The content check moved to where the SPIR-V is
  read (the maker), as the file cache's `Look::Size` had it.
- **Do not `VACUUM` or rewrite a large database while the disk is busy.** Moving the first import to the split
  tables in place (`INSERT .. SELECT`, `VACUUM`) took 13 minutes for the 220 MB file; for the 932 MB one it wrote
  6.5 GB and then hung in btrfs `wait_reserve_ticket` (no unallocated space, a mass delete running); the VACUUM was
  stopped (a killed VACUUM leaves the file as it was). `tr-47f1b8228110a40e.sqlite` is 1.6 GB for that reason,
  0.7 GB of it free pages: `sqlite3 <file> VACUUM` on a quiet disk, or delete it and `vk-store import` again.
- **`fsync` on btrfs took 17 s** while the maintainer deleted millions of files (`btrfs_sync_log`). Only the
  writer thread and `vk-store` ever sync (at WAL checkpoints and when a file is made); with the writer stuck the
  queue fills and writes are dropped and counted, nothing else waits.
- **`<name>.new` + `mv` loses the file mode** when the new file was written by a script: `store-warm.sh` was not
  executable for about a minute at 16:11. Use `chmod --reference=<old> <new>` before the `mv`.
- **A run that dies before vk.log exists is not this code**: d3 ended with the title's int3 at rva 0x19f4f58
  right after "title window fitted .. to=(1024, 576)" (live-bridge.md: the next run can die at start), before the
  renderer thread existed. The rerun (d4) passed.
- **A child test process's first line** comes after libtest's `test <name> ... ` on the same line (with
  `--nocapture`): match with `contains`, not at the line's start.
- **The warm step must see every switch the run sees** (2026-12-04, T10-A): the key comes from the environment
  of the process that computes it (`cache_folder` runs `translate-dir --fingerprint` there). play.sh ran
  `store-warm.sh` before it exported `EXTRA_ENV`, so a run whose `EXTRA_ENV` named its own dxil-probe warmed
  `tr-309e8bb5cf0d9306` and read `tr-e3d4e7b017d81a15`: 3,844 shaders translated during play, and nothing in the
  logs said the run was cold. How to spot it: `<run>/warm-key.txt` (play.sh compares the two keys after the run,
  `COLD:` on a mismatch) and the `N stale of M` line at the end of `<run>/store-warm.txt`.
- **The warm-up was tied to the Vulkan pipeline cache file** until 2026-12-07 (builds-deep ruling, groundwork 5):
  `warm_init` made the list only when the cache file had a path, a leftover of the warm list file that once sat
  beside it. `VKB_NO_PIPELINE_CACHE=1` therefore also turned the warm-up off, and an A/B "without our cache
  file" would have measured "without the warm-up". A switch that turns one thing off must be checked for what
  else reads the value it clears.
- **A rebuild alone made a new key** until 2026-12-14: the key held translate-dir's binary bytes, so any rebuild
  (a comment, a test, a build in another folder) started a new database and translated the ~5,000 shaders of the
  recorded pipelines again (1.4 GB, ~254 s of CPU, T10-A). All 19,166 stored shaders take 3.6 GB and ~700 s of CPU
  (54 s and 84 s of waiting, 2026-12-14). The key now holds the token form of the translator's source and its lock file (`docs/tools.md`, "The
  translator key"; idea after larp-amd `2e27d2c` / KittyGasm `71eda57`, our own lexer). A path dependency's source
  would not be in it: victory-shader has none, and its test `this_crates_tree_leaves_out_its_test_files` fails when
  one appears. A translator change still runs the whole-store DXIL diff (rule 15) and bumps `TRANSLATOR_VERSION` when its
  output changes.
- **The key did not see dxil-spirv's library** until 2026-12-14: dxil-probe is a 53 KB wrapper, and the converting is done by
  `libdxil-spirv-c-shared.so.2`, which the probe loads from its build folder. Building the library again at another
  commit left the probe's bytes, the key and every stored SPIR-V as they were. How to spot such a gap: run `ldd` on each tool
  whose bytes stand for "what it does".
- **Key on a file, not on a list of functions**: on 2026-12-14 the key first named vkback's own functions one by one. The
  list missed the warm step's own call of translate-dir the same day, and the test that was to find such gaps had to
  guess from names what Rust's compiler knows (43 exceptions for 187 lines of code, and three gaps in it at the next
  review). Now all that decides a row is in one file, `shader/row.rs`; the key takes the file, the compiler keeps the
  row's parts private, and a short test says that nobody else starts the tools or makes a row.
- **The batch lost a row when one hash was asked for under two stages** (until 2026-12-14): it kept the stage by hash, and
  translate-dir's answer does not say which stage was asked for. Each stage has its own folder and run now.
- Reflink-copying the store's 60,000 small files took over 3 minutes, the same data as two SQLite files copies in
  under a second: the file-per-shader cost in one number.

## Transition and clean-up (for the maintainer)

- Builds from before this branch still read and write the store's files (`containers/`, `states/`,
  `pipelines.jsonl`, `shaders.txt`, `cache/`); new builds only the databases. Both can run side by side. To catch
  the databases up with what old builds added: `vk-store import -` (source data only) or `vk-store import
  <tr-folder>`.
- Once no old build runs any more: `rm -r ~/.local/share/victory/shader-store/{containers,states,cache}
  ~/.local/share/victory/shader-store/{pipelines.jsonl,shaders.txt}` (221,831 files, 15.3 GB; 12 of the 15
  `cache/` folders are `loop-*` keys no build uses, 11 GB) and `rm ~/.cache/victory/vkback/warm-*.txt` (30 files).
- New bin folders need `vk-store` beside `translate-dir` (xmerge/main-cpu-bin has it; verify/build.sh does not copy
  it yet).
- **Translator keys pile up** (2026-12-07): `db/` held 181 keys in 496 files, 191 GB (about 1 GB a key, the drawn
  shaders only), all from 12-01 to 12-07: every translator rebuild and every A/B arm with another probe or
  translator switch is a key. `vk-store gc` lists the idle ones (`docs/tools.md`). Its "last used" is the database
  file's modification time only: the `-wal`/`-shm` files are made by any open, and on 12-05 something opened
  nearly every key (190 such files that day), which would have counted every key as used. A run that only
  reads a full database writes nothing to it, so `vk-store warm` marks the database it warms.
- **A rebuild alone made a new key** until 2026-12-07: the key held translate-dir's binary bytes, so any rebuild
  (a comment, a test, a change elsewhere in the crate) started a new ~1 GB database and a whole re-translation
  (~254 s of CPU, T10-A). The key now holds the token form of the translator's source (comments, doc comments
  and `#[cfg(test)]` code left out; idea after larp-amd `2e27d2c` / KittyGasm `71eda57`, our own lexer) and
  translate-dir's Cargo.lock, so a dependency bump still moves it. Not in the key: the compiler and the build
  profile (the translator is plain deterministic code; `debug_assertions` and the `diagnostics` feature are in
  the fingerprint), and any path dependency's source (victory-shader has none; its test
  `this_crates_tree_leaves_out_its_test_files` fails when one appears). The rectangle stages stay keyed by the
  rect-gs binary inside each database (`Tools::rect_tool`). A translator change still runs the whole-store DXIL
  diff (rule 15) and bumps `TRANSLATOR_VERSION` when its output changes.

## Open

- vk-replay keeps its translations in `<out>/shader-cache/replay.sqlite` without a translator key (as its folder
  had none before).
- `VKB_MSDEBUG` (mesh debug patch) still translates and writes files on the renderer thread (lib.rs
  `patch_mesh_debug`): a debug switch, off in every normal run.
- The store's start read is taken at a present; pipelines the title creates before it are judged for the warm-up
  when it comes (`Warm::loaded`), and a shader asked for before it costs one lookup job.

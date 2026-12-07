# The Bink intro on vkback standalone: green and wrongly coloured frames

## Current state (2026-11-27)

- Fixed (f02dd14f, in greenfield/main): the title writes the video planes through other views
  of the same pages; vkback now guards those views (`live_cover`, 6ff753d7) and re-covers them
  after each write through them (`LiveGuards::covers`). b9: correct colours, every frame
  advances, user-confirmed; no fps loss in the world (w1 vs w0).
- Open: the cost of refilling the planes each frame is not measured; `covers` drops entries
  past 65536.
- Earlier entries on the green intro (live-bridge.md, live3) are background only.

Branch `greenfield/fix-bink-green` (worktree `<checkout>`), runs in
`<scratch>/bink/b1..b7`, run script `<scratch>/bink/run.sh <abs dir>`
(drive.sh: `PRESS`, `SHOT_FROM/EVERY/SHOTS`, `TRACE_AT`, `MAPS_AT/MAPS_RE`, `RDC_AT/RDC`, `END_AT`).

## Cause (2026-11-27), *Solid* (b3, b5, b6: one run each, consistent)

- **The video is 3 frame sets of planes:** a 3840x2160 R8 Y plane plus two 1920x1080 R8
  chroma planes each (DXGI 61, linear), at title 0xb4c6.., 0xb4ca.. .. 0xb4f2.. (b3/b5/b6
  `[texlog]`). One draw (`pixel:e370f602...`) samples Y, Cr, Cb (b5 `shot.trace.txt`).
  Nothing on the GPU writes the planes in an intro frame: the CPU (BinkAsy) writes them.
- **The title writes them through other views of the same physical pages.** Every plane page
  is also mapped at title-0x600000000 (e.g. 0x54e200000 for 0xb4e200000) and at 0xe58xxxxxx,
  both `rw-s` (b6 full `/proc/<pid>/maps`, matched by dmabuf inode and offset).
- vkback's guards (`watch::live_protect`) made only the texture's own blocks read-only. So
  the planes stayed `r--s` and never faulted for the whole video (b5 maps at +8 s into the
  video). No WRITTEN report reached their addresses after the watch went up, and
  "textures marked" stayed 0. A plane GPU-filled once kept that first fill (zeros).
- **Which planes look right depends on the run's placement.** A plane placed linear in place
  (`make_linear_in_place`, VkImage on umem memory) reads live memory. One that is not (a
  64 KiB pool mapping too short: "linear texture not in place ... 8294400/3866624") is the
  frozen copy. b3: 2 of 9 planes in place, so frames were green or mixed. capture-tools/r5
  (9 linear in place instead of 8, no shots): no flicker, but badly wrong colours (maintainer
  observation). That fits frozen Y with live chroma. Not RenderDoc timing.
- **Reference (rule 9):** the D3D12 path guards umem ranges too (watch.rs
  `kernel_written_here`: no GetWriteWatch for umem). But its `protect()` = `protect_here` +
  `cover()`, and `cover()` makes every other view of the pages read-only (`protect_alias`,
  views from `inplace::shown_elsewhere`, registered by xmem `title_memory_view`). `open()`
  opens and notes every view. It also hashes each texture every 8th frame
  (texture.rs `refresh_timed`) for "a write through another view". vkback had neither.

## Fix state: fixed (f02dd14f on greenfield/fix-bink-green, 2026-11-27)

- 6ff753d7: `live_protect` covers the other views like `cover()` (`live_cover`). Kept: the
  full fix builds on it.
- **f02dd14f (the full fix):** a write through another view guards the vkback block again,
  so its cover comes back. `LiveGuards::covers` notes, per other-view block made read-only by
  `live_cover`, which vkback block it covers; `live_take_written` turns a written range that
  hits a covered block into "guard that vkback block again (re-cover its views) and tell it as
  written". Removes `VKB_TEXLOG` (cd2be21b); the N-frames shot/RenderDoc requests stay.

## Second cause (b8, 2026-11-27), *Solid* (one run, matches b7 and the maintainer's view)

- Every plane page has **three** views: the texture's (0xb4..), the title's writer
  (title-0x600000000, 0x54..) and one at 0xe5... `shown_elsewhere` finds both others (they are
  registered by xmem `map` -> `title_memory_view`); at the start `live_cover` protects all of
  them (b8 temporary per-plane census: other-view blocks protected 68/68, 254/254).
- At the video's start (~t=26 s of the census) exactly half of the other-view blocks lost
  protection (34/68, 127/254) and **stayed open until the run ended**; `/proc/<pid>/maps` at
  +14 s into the video: 0x54.. `rw-s`, 0xb4.. and 0xe5.. `r--s`. LIVE_ALIASES stayed at 517
  (no re-cover ever ran); 0 uncovered.
- Why: a write through 0x54.. goes to watch.rs `open()`, which with `VICTORY_OPEN_ONE_VIEW`
  (default on) opens only the written view and notes the write at that address. The texture
  was marked once by device address, but `live_take_written` re-guards only vkback's own blocks
  inside written ranges; 0x54.. is none of them, so nothing re-covered it. Every later frame
  was unseen: planes kept frame 1 (b7: each refilled exactly once; maintainer on b8: frame 1
  interlaced with live frames, wrong colours).
- Reference (rule 9): the D3D12 path re-covers through the texture's next refresh: the
  texture is not clean, its refresh copies it and calls `protect()` -> `cover()` ->
  `protect_alias()` (watch.rs `protect` ~2193, `cover` ~2221, `protect_alias` ~2249), which
  makes every other view read-only again. Its last net is texture.rs `refresh_timed` (~1273):
  a texture in view memory is hashed every 8th frame (`HASH_EVERY`, by address so textures take
  turns) to catch writes through other views. vkback has no per-texture refresh asking, hence
  the `covers` map.
- Ruled out: the video pixel shader e370f602 translates byte-identical with loop limit 4096 and
  the default 1<<20 (the prewarm loop-limit bug the maintainer found does not touch it).

## b9 result (f02dd14f's code + a temporary census): fixed, *Solid* (one run + maintainer check)

- 23 shots across the video (`<scratch>/bink/b9/shot-1..23.ppm`, `grid.png`): correct colours,
  every frame advances, no green, tinted, stale or dark frame. The maintainer watched it live: "looks
  perfect".
- Plane refills: textures marked 1377 in the video (b7: 7). LIVE_ALIASES 81680 covers, 43699 not
  covered at once (the written view rests 3 ms, `VICTORY_GUARD_REST`, so that block is told as
  written with the next batch, as `cover()` leaves it not clean).
  Do not lengthen the rest: a resting block is reported as written at every check, so a longer rest
  repeats work. At 20 ms (2026-12-07, an A/B/B/A at 1280x720) texture refills rose 7-9x in the city
  and on the boat, GPU time per frame rose by about 8 ms, and write faults fell only about 15 %.
- World check (`<scratch>/bink/w1` fix vs `w0` greenfield/main c51a0cb4, 40 s in the world
  each, no shots, build lock held, `<scratch>/bink/wrun.sh`): median 15.9 vs 15.4 fps, p10 11.9
  vs 12.1 (37 one-second samples each, from 5 s after entering the world). No fps loss; the
  difference is noise (load 6.8 vs 10.8 at the start).

## Open

- Cost: each Bink frame refills an 8 MB Y plane plus chroma (GPU detile); "tex: refresh dirty"
  in the intro profile not measured yet.
- A RenderDoc pair of the intro (`RDC_AT=40 RDC=2`) was not needed.
- `covers` keeps entries of textures vkback let go until it holds 65536, then drops them.

## Tool notes

- The intro starts only after pressing A on the account picker (about 30 s after start): one
  Enter at 32 s, no more (more could skip the video). The video lasts about 25 s.
- Shots with the raw source dump take about 1.5 s each. Frames in a row skip the dump now.
- `/proc/<pid>/maps` of the game process shows guard state (`r--s` = guarded) and aliases
  (same dmabuf inode + offset at several addresses), without any code.

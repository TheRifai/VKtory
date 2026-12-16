# vkback present: into the title's own window

*Merged 2026-11-29 (merge-1129): `VKB_PRESENT_BLIT` removed (its removal condition, the maintainer's look, met by the test-1129b play test); the blit stays only where the area filter does not apply.*

## Current state (2026-11-30, present-pacing)

- **Pacing:** FIFO swapchain (vsync, no tearing), surface minimum but at least 3 images plus one (4 on Xwayland), the
  title never waits for the display (acquire timeout 0, present on the submission thread). The title window is
  **borderless full screen** on the primary monitor (victory-hle lifecycle.rs `full_screen`), so KWin turns VRR on and
  each frame is shown when it is ready (48-165 Hz on the LG; below that amdgpu repeats frames). No windowed mode any
  more. Details and numbers: "Pacing: vsync, full screen, VRR" below.
- **Blit ring (2026-12-07, `VKB_BLIT_RING`, default 0 until its gate):** up to three blits in flight instead of one,
  so a frame finished while the previous blit still waits behind the GPU is shown instead of dropped. See "The blit
  ring" below. With a lifted `VICTORY_FRAME_RATE` it goes on by itself.

- **Frame rate (2026-12-15, `VICTORY_FRAME_RATE`, default off until its gate):** lifts the title's 30 fps limit.
  See "Lifting the title's 30 fps limit" below.

## Earlier state (2026-11-27)

- Done and in greenfield/main (c51a0cb4): vkback presents into the title's own Wine window
  through a child X window on its own xcb connection; input stays Wine's. One window, picture
  and keyboard proven (runs n1, n2, c1).
- Limits: winex11 only (no Wayland); shadow mode (`VICTORY_VKBACK=1`) shows nothing from vkback.
- Open: `present: window show` costs about 2 ms of renderer time per present (not looked into);
  window shots stalled the renderer (perf-spikes.md); *fixed 2026-11-29 (fastshot):* present/shot.rs, 12-37 us per shot.

Branch `greenfield/present-game-window` (2026-11-27). Code: `greenfield/vkback/src/present.rs`,
`present/xcb.rs`, victory-gpu `vklive.rs` (`send_window`), victory-hle `lifecycle.rs` (the hook
reports the title's top-level window).

## How it works

- **X11 event tests:** `real_events_decode` uses events and errors from an X server. A set
  `DISPLAY` can still point to a server the process cannot reach, and headless CI needs a
  server of its own to exercise the test. The CI job starts Xvfb for this check. To run it
  locally with Xvfb and xauth installed, run from `greenfield/`:
  `xvfb-run -a cargo test -p vkback --lib --locked present::xcb::tests::real_events_decode -- --ignored --exact`.

- **winex11 keeps each HWND's X window in the window property `__wine_x11_whole_window`.**
  *Solid* (Proton experimental_11.0 winex11 window.c `whole_window_prop`, set in
  `create_whole_window` and removed in `destroy_whole_window`; the string is in Proton
  Experimental 11's winex11.so). The PE side reads it with `GetPropW` and hands it over with
  `OP_LIVE_WINDOW` (30): at the first present, then once a second (winex11 makes the whole
  window again on some style changes). There is no client-window property in Wine 11.
- **We mirror winex11's Vulkan client window.** Wine's own Vulkan surface is a child X window
  of the whole window (init.c `x11drv_client_surface_create` -> window.c `create_client_window`:
  bit/win gravity NorthWest, backing store NotUseful, border 0, no input mask, placed at
  client - visible offset). vkback makes the same kind of child on a connection of its own
  (`xcb_connect(NULL)`, the process's DISPLAY), at (0,0) with the whole window's size, and
  puts the swapchain on it. It watches the whole window with StructureNotify (each client has
  its own event mask on a window) to follow its size, see minimise (unmap) and destroy.
- **Input stays Wine's.** The child selects no input, so the X server sends keys and the
  mouse on to the whole window, as for winex11's own client window.
- **xcb, not Xlib.** *Solid* (winex11 x11drv_main.c `error_handler`/`ignore_error`): Xlib's
  error handler is process-wide, winex11 installs its own, and it passes errors on displays it
  doesn't know to Xlib's default handler, which exits the process. One BadWindow on our own
  Xlib display (a resize racing a destroyed game window) would end the title. On an xcb
  connection errors are events we read; vkback counts them and logs each kind once. umem's
  instance enables `VK_KHR_xcb_surface` for this.
- **Whole window = client area here.** *Solid* (run n1): the title window's client was
  2560x1414 when created, the whole window 2552x1406 a moment later (mid-maximise), then the
  window manager set it to 1880x1052 and later 2520x1412; the presenter followed each change
  ("the game window is now WxH; swapchain made again"). With a decorated, managed window
  winex11's visible rect is the client rect, so a child at (0,0) covering the whole window covers
  the client area. A Wine-drawn frame (an undecorated window with WS_CAPTION) would be covered
  too: not seen with this title.
- **GetGeometry on a gone window gives BadDrawable (9), not BadWindow (3).** *Solid*
  (unit test `present::xcb::tests::real_events_decode`, against the X server).
- **A top-level window's resize goes to the window manager.** *Solid* (same test): a
  ConfigureWindow on a child of the root is redirected (SubstructureRedirect) and not applied.
  Our child sits one level down in Wine's window, so it is resized directly.

## Limits

- **Only winex11.** Under winewayland `__wine_x11_whole_window` is never set; the PE side logs
  once that nothing can be shown. Wayland support is out of scope.
- **Shadow mode (`VICTORY_VKBACK=1`) shows nothing from vkback**: the D3D12 path's DXGI swap
  chain owns the title's window there, and no window is sent. `VKB_LIVE_SHOT` needs a
  presenter, so it does not work in shadow mode either.
- In standalone there is no DXGI swap chain at all (`queue.rs` skips the host present when
  `standalone_present()`; no "presenting to a window" line in standalone logs), so nothing else
  presents into the window.
- A resize waits for the device to go idle (`recreate`): without
  `VK_EXT_swapchain_maintenance1` only that says the old swapchain's images are done. Rare
  (maintainer resizes), so not worth more yet.

## Measured (2026-11-27, intro and first cutscene, same driver, b1 = main-cpu, n1 = this branch)

| | b1 (own 1280x720 window) | n1 (game window, 1880x1052 then 2520x1412) |
| --- | --- | --- |
| presents per second, 40-100 s | 17.0 | 17.6 |
| present -> shown (renderer), median / p90 | 2.7 / 7.0 ms | 3.1 / 8.6 ms |
| present to present, median | 33.4 ms | 33.4 ms |

*Inconclusive* (one run each): the small rise in present cost fits the larger blit (3.9x the
pixels). The multi-second present spikes in both runs are `VKB_LIVE_SHOT` readbacks (the shot
waits for its fence and writes the PPM on the renderer thread), not the window.

## Proof runs (<scratch>/window/)

- **One window.** *Solid* (n1, n2): `_NET_CLIENT_LIST` holds only the title's Wine window
  ("Americas", 0x1e00001) at 42/75/100 s; on main-cpu (b1) there was a second one,
  "VIctory vkback (live) | frame ...". The maintainer watched n1 and confirmed the picture is in the
  game window.
- **The picture is in the game window.** *Solid*: `import -window 0x1e00001` (X GetImage of
  the Wine window) at 75 s shows the title's cutscene: `n1/xwin-75.png` (world draws, up to
  7358 draws/frame).
- **Keyboard through X reaches the title.** n2: no keys file; `tools/xkey.py` sent Return
  (XSendEvent, propagate) to our child window every 4 s from 30 to 70 s, with one synthetic
  FocusIn first; the game window was the active window throughout (`_NET_ACTIVE_WINDOW`
  0x1e00001). The title went from the intro (44 s) into the cutscenes (77 s, 100 s), as b1 did
  with the keys file. *Solid*: control run c1 (same build, no input at all) stayed on the
  account picker screen at 44, 77 and 100 s, so the X-sent keys moved the title on.

## Open

- Shadow mode has no vkback picture (see Limits); fine while standalone is the target.
- The Bink intro shows green (`n1/shot-1`), in b1 too: not a present issue (gf-bink's work).
- `present: window show` costs about 2 ms of renderer time per present in both builds
  (120-140 ms per 60 presents); not looked into.

## Downscale into the window: area filter (present-scale, 2026-11-29)

- The title presents 3840x2160 `R8G8B8A8_UNORM` (SDR, display-encoded values; the swapchain is `B8G8R8A8_UNORM`,
  `SRGB_NONLINEAR`). Window 1880x1052 in the runs (letterbox 1870x1052, shrink 2.05x); the old one-tap bilinear
  `vkCmdBlitImage` skips source pixels at any shrink above 2x (broken chain-link wires, shimmering foliage).
- Now (greenfield/present-scale, `present/scale.rs`, `shaders/present_scale.comp`): compute AREA (box) filter in linear
  light (sRGB decode, coverage-weighted average, encode) into an intermediate RGBA8 STORAGE image sized to the letterbox,
  then a 1:1 (NEAREST) blit into the swapchain image and the held copy. Same size, an enlargement, an unsampleable source
  or `VKB_PRESENT_BLIT=1` keep the bilinear blit. Float sources are averaged as already linear (none presented so far).
- Cost (timestamps around barrier wait, dispatch and copies, logged every 256 presents): filter 0.09-0.23 ms (GPU clock
  dependent), old blit 0.034 ms.
- Proof: the raw source dump (`shot-N.src.bin`; since fastshot 2026-11-29 only on request, `touch <run>/shot.src`) reproduces both pictures offline (<scratch>/pscale/offline.py): the
  game's shot equals the numpy area filter to 1 8-bit step (mean 0.000), the blit run equals the numpy bilinear (mean 0.02).
  So the A/B is on the exact same frame; crops in <scratch>/pscale/*.png.
- Overlay (compile line) frames did not occur in any present-scale run (stalls stay under the 200 ms threshold even with a
  cold RADV cache), so the overlay's compose over the filtered held copy was not seen on screen; the held copy itself is
  filled every frame (keep is on by default) and ran clean under VK_LAYER_KHRONOS_validation.

## Lifting the title's 30 fps limit (2026-12-15)

Code: `crates/victory-loader/src/frame_rate.rs` (the change of the title, `VICTORY_CLOCK_LOG`), victory-gpu `frame.rs`
(`keep_interval`). Places and code from PengVIn (4789c53, GPL-3.0). Run in the city, the boat scene and the
prison, and 30 minutes in the city (2026-12-16, untimed). Offsets are 1.0.2.1's, read in the executable.

- **Our frame clock alone must not go faster.** *Solid* (read, and the title's own functions called in the test
  `the_titles_clock_follows_real_time_only_with_the_change`): `+0x2226040` moves a timer by the frame's measured time,
  kept between the shortest step (`+0x6849844`) and 1/15 s. The shortest step is 1/(frame-rate setting), 1/30 s. So 40
  frames of 25 ms move the game 1.33 s in one second.
- **The change:** the rate that the shortest step is made from (`+0x2241fd0`) becomes 1000, so the step is 1 ms. For a named
  rate, the two reads of the setting that make the title's frame time (`+0x1e0fc62`, `+0x224359a`) give that rate.
- **Our clock keeps the rate's interval itself.** The title takes its interval from a table of whole parts of the display's
  rate (`+0x247ab10`): on our 60 Hz mode it would ask for 16.7 ms at 40 fps.
- **What else follows the title's frame time:** its clean-up per frame (all at 30 fps, 0.7 of it at 40, half from 60), a
  script query for the rate, and a limiter that only its menus and loading screens use.
- **`uncapped` leaves the title's rate at 30:** the clean-up per frame stays as it is, so it can never fall behind, and scripts
  are told 30. 40 is the consistent rate to play at; `uncapped` is for measuring. It still keeps 240 a second (4,167 us):
  without any limit the start screens ran at about 1000 (gate run, 2026-12-16).
- **Values:** `off`, `uncapped`, 31 to 240. **Only 40 and `uncapped` have been run.** `clock-only` (diagnostics builds) is the
  counter-check: our clock at 25 ms without the change, so the game must run too fast. Never play with it.
- **The blit ring goes on with a lifted rate** (`tools/proton-run.sh` sets `VKB_BLIT_RING=1` and logs an INFO line). With one
  slot, uncapped showed fewer frames than 30 fps mode: boat 24.0 of 35.2 made a second, prison 19.5 of 36.4. With the ring:
  36.0 of 36.0 and 37.2 of 37.2 (2026-12-16, untimed runs). `VKB_BLIT_RING=0` set by hand is obeyed, with a WARN line. The
  script reads the switch, not the loader: if the loader leaves the change out (another title build), the ring is still on.
- **In 30 fps mode the game runs 7-10 % fast** (one minute of city, boat and prison; 5.7 % over 30 minutes; 2026-12-16).
  The title times its steps by when the GPU has finished a frame, 25 to 45 ms apart here, and counts each step under 33.3
  ms as 33.3 ms. With a lifted rate the shortest step is 1 ms, and the game keeps real time.
- **`VICTORY_CLOCK_LOG=1`** logs `title clocks` every 10 s: `wall_ms`, `game_ms`, `game_steps`, `unlimited_ms`, `frames`,
  `shortest_step_ms` and `world` (weekday, day, month, year, hours, minutes, seconds, milliseconds). Game speed is the growth
  of `game_ms` over the growth of `wall_ms`. A timer is milliseconds (u32), then its number of steps (u32). `game_ms`
  (`+0xabbef40`) stops in a pause and slows in slow motion; `unlimited_ms` (`+0x74fa558`) does too, but without the shortest
  and longest step. Cost: one thread that wakes every 10 s.
- **30 minutes in the city:** `uncapped` against off, same plan: 32.7 against 28.3 frames shown a second, 0.62 % against
  0.89 % of frames over 66.7 ms, game speed 0.993 against 1.057. It starts at about 38 a second and is near 29 in the evening.
- **Not looked at:** game code that counts frames instead of time, sound against picture in cutscenes, a steady 60.

## Pacing: vsync, full screen, VRR (present-pacing, 2026-11-29/30)

Question (maintainer 2026-11-29): play looked smoother in the OBS preview on a 60 Hz screen than in the game window on the
165 Hz screen. Maintainer decision: vsync for console parity, never the double-buffered snap (30 -> 20/15); then, after the
measurements below, full screen + VRR as the normal way the game runs.

- **What the surface offers** *(solid, vulkaninfo on Xwayland, Mesa 26.3.1 RADV, KWin 6.8.3, xorg-xwayland 24.1.15)*:
  IMMEDIATE, MAILBOX, FIFO, FIFO_RELAXED; minImageCount 3 (MAILBOX 4); VK_KHR_present_id/present_wait,
  VK_EXT_present_timing, VK_EXT_swapchain_maintenance1 offered by the device.
- **The title asks for 33.333 ms** (SetFrameIntervalX; frame.rs paces with its own clock, not the display) *(solid,
  log "frame interval")*. trustno1 bacb40209: the title picks the interval from its 30 fps setting and the display's
  60/120 Hz. On 164.96 Hz that is 5.5 refreshes a frame: even perfect frames show 5,6,5,6 refreshes apart
  (30.3/36.4 ms); on 60 Hz it is exactly 2. *Likely* most of "smoother on the OBS screen" (not measured on screen).
- **Reference:** victory-gpu host.rs present: `Present(0, 0)` on FLIP_DISCARD without the tearing flag (mailbox in
  vkd3d-proton), so the D3D12 path did not vsync either; not followed (the console flips at vblank). PresentX's
  present parameters are not read (queue.rs `present`).
- **Windowed, vsync changes nothing** *(solid, one boat MEASURE pair, old1 IMMEDIATE vs fifo1 FIFO 4 images)*: KWin
  composites windows at its refresh, so neither mode tears and the display intervals were the same: fps 24.3 vs 23.7,
  on-screen interval mean 43.1/43.8 ms, sd 22.7/26.0, frame-to-frame change p50 8.8/8.6 ms, vkQueuePresent to on
  screen p50 12.5/13.4 ms. The vkQueuePresent call (submission thread) p50 0.33 ms, 12 calls over 5 ms in both runs
  (FIFO does not make it wait: Mesa's X11 WSI hands FIFO presents to its own thread).
- **The maintainer plays maximised, not full screen** (play runs: 2520x1412), and DP-3's KWin policy is "Vrr: Automatic",
  which engages for full-screen windows only. Before 2026-11-29 the window was fitted and maximised (lifecycle.rs
  `fit`/`maximize`, removed).
- **Full screen engages VRR** *(solid, fs1)*: the title window is made `WS_POPUP` at the primary monitor's size;
  winex11 announces it as `_NET_WM_STATE_FULLSCREEN` (window.c `update_net_wm_states`: covers the monitor, no
  caption). Swapchain 2560x1440 FIFO, 4 images. The 165 Hz screen's CRTC property VRR_ENABLED read 1 for the whole
  world part of the run (0 for the first 38 s, the loading screens, and after the run ended; world from 40 s). fps 23.96 (old1 24.3,
  fifo1 23.7: inside the spread), no device loss, presents 4506 shown 4350 (old1 4614/4422: the same skip rate).
- **But not in every run** *(observed, gate1 2026-11-30, same build)*: VRR_ENABLED was 1 during the loading screens
  (2-22 s) and 0 for the whole world part. *Guess, not proven:* KWin's "Automatic" follows the ACTIVE window, and
  focus was elsewhere during that agent run (the maintainer at the PC). vrrwatch.sh now logs `_NET_ACTIVE_WINDOW` next to
  VRR_ENABLED to settle it; the maintainer's own play (game focused) is the case that matters.
- **Below the VRR range:** the LG ULTRAGEAR's EDID range is 48-165 Hz; 165/48 > 2, so amdgpu DC's below-the-range
  program (frame doubling, LFC) shows a 24 fps frame twice at 48 Hz rather than dropping out of VRR *(from the
  driver's design, not measured on screen: its state is only in root-only debugfs)*.
- **Limit of the on-screen trace:** the `onscreen` times (vkWaitForPresentKHR returned) are not locked to refreshes
  even windowed at a fixed 165 Hz (interval / 6.06 ms is spread over all fractions), so Xwayland's present-complete
  events arrive with ms of jitter. They give the latency to the display and the interval spread, but cannot prove
  VRR cadence; VRR_ENABLED does that. VK_EXT_present_timing (offered) would give real display times if needed.
- **The maintainer's eye decides** (smoothness is subjective, maintainer 2026-11-29): the play build goes to the maintainer.

## Handing the present to the submission thread: the fence and swapchain stay in use until it has run (2026-11-30)

- **Cause:** `show` sets `in_flight` when it hands the blit to the submission thread, before that thread has called
  `vkQueueSubmit(.., fence)` and `vkQueuePresentKHR(swapchain)`. The next `show` then called `vkGetFenceStatus`/
  `vkResetFences` and `vkAcquireNextImageKHR` while the other thread could still be inside those calls. The fence
  and the swapchain are externally synchronized parameters (Vulkan spec, "Threading Behavior"); a signaled fence
  does not mean the present has returned. RADV accepted it, so nothing showed on screen.
- **How to recognise it:** `UNASSIGNED-Threading-MultipleThreads-Read`/`-Write` under the validation layer, naming
  threads `vkback-live` and `vkback-submit`. Measured on an RX 6800 XT (RDNA2, Mesa 26.3.1), base commit ac9badb, one
  run with thread-safety checks: three reports, all `VkFence` (`vkGetFenceStatus` vs `vkQueueSubmit`). The swapchain
  pair did not fire in that run (timing-dependent).
- **What holds:** the renderer touches the fence and the swapchain only when `Out::queued` is 0 (comment at the check in
  `show`).
  With the blit ring (2026-12-07) the fence in question is the newest slot's: older slots' fences are polled while a
  present is queued, the newest one never (present/ring.rs).

## The compile line's blend read past its panel (2026-12-01)

- `present/blend.frag` indexed the panel's buffer by the fragment's position without a bound, and
  helper invocations outside the quad read too: up to a row past the buffer. RADV reads on.
  NVIDIA's driver (620.73) takes an MMU fault and loses the device at the first present that shows
  the line, the world's start (Xid 13, 109, 31; `VK_EXT_device_fault` named the page after the
  panel's buffer). The coordinates are clamped to the panel now; 10 world runs since without a
  fault there.

## The blit ring: why frames were made and not shown (show every frame step 2, 2026-12-07)

- **Measurement:** per-reason skip counters (PR #60) in 12 scripted A/B/B/A runs (combo2, city70/prison/boat,
  3840x2160 frame in a 1280x720 window, FIFO, 4 swapchain images, RX 9070 XT): "previous blit not done" was 92-98 % of
  all skips (96-341 a run); "previous present queued" 0-11; "no free image" 0. Made minus shown fps was 0.2-1.5
  (up to 5 % of frames). The present filter's own GPU time was 0.07 ms a frame, so the blit's cost does not decide it.
- **Cause:** one command buffer and one fence for the blit, and the blit runs on the one queue behind its frame's GPU
  work (about 30 ms). A frame whose present came while the previous frame's GPU work, and so its blit, was still
  running found the fence unsignalled and was dropped; the swapchain had free images all along. How to recognise it:
  the "blit" count in the F8 panel or the `present skips so far` line rises while "image" stays 0.
- **What the ring changes:** K = 3 slots (command buffer, fence, acquire semaphore, the panels' pixel buffers, the
  filter's set, view, intermediate and timestamps, the screenshot copy), used in turn and retired oldest first. Three
  because the swapchain has four images: one on screen and three in flight; a fourth slot could never get an image.
  A full ring still skips, before the acquire: an acquired image must be presented and a submitted blit cannot be
  taken back, so "replace the oldest" fits only a present thread of its own (step 3).
- **A fault found on the way:** a failed blit submission left its fence unsignalled for ever, and the presenter was
  kept, so every later frame was skipped as "previous blit not done". A failed submission (and any error after a
  successful acquire, which leaves the acquire semaphore with a pending signal) now ends the presenter; the next
  frame makes a new one. `vkGetFenceStatus` errors are no longer read as "done" (a lost device would have handed
  unread screenshot copies on).
- **The present source needs no extra hold:** the title's frame image is freed only once the backend's timeline passes
  the serial it was retired at, which is signalled by a submission that went to the queue after the blit, and a
  semaphore signal waits for all earlier submitted work (comment at `record_blit` in present.rs). This holds for any
  number of blits in flight.
- **Status:** built and unit-tested; the GPU gate (A/B/B/A at 3840x2160 in city, prison and boat, a short 1280x720
  leg for the filter path) decides the default.

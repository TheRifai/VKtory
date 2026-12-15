#!/usr/bin/env python3
"""Offline check that play.sh ends a run cleanly when it is signalled, and that lock.sh keeps its lock until then.

An owner closing gamescope (Alt+F4), a closed terminal, Ctrl-C or the queue stopping sends TERM, HUP or INT to
play.sh, to its whole process group, or both. Before 2026-12-08 the shell running the title died at once: no EXIT
line in log.txt and no `wineserver -k`, so Wine processes (winedevice.exe) outlived every such session; lock.sh died
too and let the GPU lock go while the run still ended.

Each case starts play.sh in a session of its own with:
- a stub title (a script that runs until it is killed);
- a stub wineserver whose -k ends that title and notes whether the GPU lock was held at that moment;
- the real save.sh (VKTORY_SAVE set) and the real lock.sh (with VKTORY_LOCK=1).
Then it sends the signal and checks:
- play.sh returns 128+N, and log.txt has one EXIT line, EXIT 128+N;
- wineserver -k ran, with the lock on while the GPU lock was still held, and the lock is free afterwards;
- the saves from before the run are back and no before-run-* copy is left;
- loud-summary ran;
- no stub title process is left.

Also covered:
- a timed run (RUN_SECS: timeout puts the title in its own process group, so only wineserver -k ends it);
- the reader of play.sh's output gone before the signal;
- a signal during the save step (no title is started);
- two TERMs;
- a title that ignores TERM, under a wineserver that ends nothing (the 20 s / 25 s fallback);
- stdin kept through every level;
- lock.sh build alone (a group Ctrl-C ends the whole command tree and frees the lock; its status passes through);
- a title that ends by itself (its own rc, no signal line);
- the helpers (HANG_CATCH=1, HANG_SCHED=1, the real hangcatch.sh and schedsamp.py): they end by themselves on the
  EXIT line; a helper that does not end is stopped before the last wineserver -k; a signal with them on (the gate
  form); and with both switches off neither starts.
- a run that ends by its own limits: RUN_SECS counted from world entry (a slow start takes nothing from it),
  RUN_WAIT_SECS when no world shows; both 124, with the reason in run-secs.txt and no signal line;
- the warm-key check: a run whose translator key is not the one the warm step filled ends with 3 ("COLD"), one with
  the same key keeps its status, and a signal's 128+N stays.
- the failure snapshot itself (a 1 s forced timeout): when play.sh does not return in time, the failure message carries
  the output read so far, the processes left in its session with CPU time and signal masks, their open files next to
  the test's own pipe, and the run's log tails.

Every shell is started with INT and QUIT at their defaults (signals_at_default). bash cannot trap a signal that was
ignored when it started, and a parent started in the background by a script (local CI's watcher) passes INT and
QUIT down ignored: without this the INT cases would pass or fail by who launched the test.

Run: python3 -I tools/test_play_signals.py (about 2 min; it starts no game and uses no GPU)."""

import os
import pathlib
import re
import shutil
import signal
import subprocess
import tempfile
import time
import unittest


def signals_at_default():
    """preexec_fn: INT and QUIT at their defaults in the started shell, whatever this test inherited."""
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    signal.signal(signal.SIGQUIT, signal.SIG_DFL)

ROOT = pathlib.Path(__file__).resolve().parents[1]
TITLE_ID = "7952987A"

# The stub title: notes its pid, its stdin and its sleep's pid, then runs until it is killed (STUB_EXIT: ends by
# itself; STUB_STUBBORN: ignores TERM and sleeps in short steps, so only KILL ends it). STUB_WORLD=N: after N s it
# logs the draw counts play.sh takes for the world. STUB_RUN_KEY: the renderer's translator key line in vk.log.
STUB = (
    "#!/bin/bash\n"
    "echo 'title up'\n"
    "[ -n \"${STUB_RUN_KEY:-}\" ] && echo \"vkback: shader cache tr-$STUB_RUN_KEY\" > \"$VKB_LIVE_LOG\"\n"
    "[ -n \"${STUB_WORLD:-}\" ] && { /bin/sleep \"$STUB_WORLD\"; for i in 1 2 3; do echo \"stats 1500 draws/frame\"; done; }\n"
    "readlink /proc/$$/fd/0 > \"$STUBDIR/stdin\"\n"
    "echo $$ > \"$STUBDIR/game.pid\"\n"
    "if [ -n \"${STUB_EXIT:-}\" ]; then /bin/sleep 1; exit \"$STUB_EXIT\"; fi\n"
    "if [ -n \"${STUB_STUBBORN:-}\" ]; then trap '' TERM; while :; do /bin/sleep 0.2; done; fi\n"
    "/bin/sleep 600 & echo $! > \"$STUBDIR/game-sleep.pid\"\n"
    "wait\n"
)
# The stub wineserver: -k ends the stub title (as the real one ends every Wine process of the prefix) after noting
# whether the GPU lock is held then. STUB_WS_NOKILL: it ends nothing.
WINESERVER = (
    "#!/bin/bash\n"
    "[ \"${1:-}\" = -k ] || exit 0\n"
    "held=n/a\n"
    "if [ -e \"$VKTORY_LOCK_DIR/gpu.lock\" ]; then\n"
    "  if /usr/bin/flock -n \"$VKTORY_LOCK_DIR/gpu.lock\" true; then held=no; else held=yes; fi\n"
    "fi\n"
    "echo \"k held=$held\" >> \"$STUBDIR/wineserver.log\"\n"
    "if [ -f \"$STUBDIR/catch.pid\" ]; then\n"
    "  if kill -0 \"$(cat \"$STUBDIR/catch.pid\")\" 2>/dev/null; then echo alive; else echo gone; fi"
    " >> \"$STUBDIR/catch-at-k.log\"\n"
    "fi\n"
    "[ -n \"${STUB_WS_NOKILL:-}\" ] && exit 0\n"
    "for f in game-sleep.pid game.pid; do [ -f \"$STUBDIR/$f\" ] && kill -TERM \"$(cat \"$STUBDIR/$f\")\" 2>/dev/null; done\n"
    "/bin/sleep 0.3\n"
    "exit 0\n"
)
# A catcher that never reads EXIT (it ends only on TERM), for the helper-stop case.
CATCH_STUB = (
    "#!/bin/bash\n"
    "echo $$ > \"$STUBDIR/catch.pid\"\n"
    "while :; do /bin/sleep 0.2; done\n"
)
# save.sh wrapper: with STUB_SLOW_RESTORE, `restore scene` drops a flag and takes 1 s before the real copy.
SAVE_WRAP = (
    "#!/bin/bash\n"
    "if [ \"${1:-}\" = restore ] && [ \"${2:-}\" = scene ] && [ -n \"${STUB_SLOW_RESTORE:-}\" ]; then\n"
    "  : > \"$STUBDIR/restoring\"; /bin/sleep 1\n"
    "fi\n"
    "exec \"$(dirname \"$0\")/save-real.sh\" \"$@\"\n"
)


def alive(pid):
    try:
        with open(f"/proc/{pid}/stat", "rb") as f:
            return b") Z " not in f.read()
    except OSError:
        return False


def run_limited(cmd, limit=5):
    """Run a read-only command with a time limit; return its text, or a "(failed: ...)" note. Never raises, never
    waits without a limit: after a kill it waits 2 s more and then gives up on the child (a child stuck in an
    unkillable kernel wait is left, reported, rather than hanging the test)."""
    try:
        c = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    except Exception as e:                          # noqa: BLE001 (best effort: report, never raise)
        return f"(failed: {e!r})"
    try:
        out, _ = c.communicate(timeout=limit)
    except subprocess.TimeoutExpired:
        c.kill()
        try:
            out, _ = c.communicate(timeout=2)
        except subprocess.TimeoutExpired:
            return f"(failed: {cmd[0]} did not end within {limit} s, nor 2 s after KILL; left as PID {c.pid})"
        out = (out or b"") + f"\n(cut: {cmd[0]} killed after {limit} s)".encode()
    except Exception as e:                          # noqa: BLE001
        return f"(failed: {e!r})"
    return out.decode(errors="replace").strip() or "(nothing)"


def snapshot(p, root, output=None):
    """What was left when play.sh did not return in time, for the failure message (2026-12-09: two SIGHUP-group cases
    timed out once in local CI under load and never again in 208 reruns; this makes the next one show what hung).
    output: what the test had read from play.sh's pipe so far (TimeoutExpired.output): the only place the outer
    shell's and lock.sh's stderr go, the "play.sh: SIG" line included.
    Best effort: each part is caught on its own, every read of another process goes through run_limited (a child with
    a 5 s limit: a /proc read of a stuck process can block), and the text is capped, so the snapshot never hides the
    timeout or hangs itself."""
    parts = []
    try:
        parts.append(f"play.sh itself: {'exited ' + str(p.returncode) if p.poll() is not None else 'still running'}"
                     " (a returned play.sh with a pipe still open means a descendant holds its stdout)")
    except Exception as e:                          # noqa: BLE001
        parts.append(f"play.sh state: (failed: {e!r})")
    try:
        if output is None:
            parts.append("output read so far: (none: the reader-gone path, or nothing read)")
        else:
            if isinstance(output, bytes):
                output = output.decode(errors="replace")
            lines = output.splitlines()[-25:]
            parts.append(f"output read so far (last {len(lines)} lines):\n" + "\n".join(lines))
    except Exception as e:                          # noqa: BLE001
        parts.append(f"output read so far: (failed: {e!r})")
    try:
        # the test's own end of play.sh's stdout pipe: the fd links below that show the same pipe:[N] hold it open
        parts.append(f"the test reads play.sh's stdout from pipe:[{os.fstat(p.stdout.fileno()).st_ino}]")
    except Exception as e:                          # noqa: BLE001
        parts.append(f"the test's pipe: (unknown: {e!r})")
    pids = []
    try:
        # the session play.sh was started in (start_new_session): timeout(1) moves the title to a group of its own.
        # time = CPU time: a shell spinning in a wait loop and one asleep look alike in the other columns.
        ps = run_limited(["ps", "-o", "pid,ppid,pgid,stat,wchan:24,etimes,time,args", "-s", str(p.pid)])
        parts.append("processes in play.sh's session:\n" + ps)
        pids = [ln.split()[0] for ln in ps.splitlines()[1:] if ln.split() and ln.split()[0].isdigit()]
    except Exception as e:                          # noqa: BLE001
        parts.append(f"processes: (failed: {e!r})")
    if pids:
        try:
            parts.append("signal masks (hex):\n" + run_limited(
                ["grep", "-H", "-E", "^(SigPnd|ShdPnd|SigBlk|SigIgn|SigCgt):"] + [f"/proc/{x}/status" for x in pids]))
        except Exception as e:                      # noqa: BLE001
            parts.append(f"signal masks: (failed: {e!r})")
        try:
            parts.append("open files (fd links):\n" + run_limited(["ls", "-l"] + [f"/proc/{x}/fd" for x in pids]))
        except Exception as e:                      # noqa: BLE001
            parts.append(f"open files: (failed: {e!r})")
    if root is not None:
        try:
            runs = sorted((pathlib.Path(root) / "data/runs").glob("*"))
            for f in [r / n for r in runs for n in ("log.txt", "play-end.txt") if (r / n).exists()] + \
                     sorted((pathlib.Path(root) / "stub").glob("*.log")):
                lines = f.read_text(errors="replace").splitlines()[-25:]
                parts.append(f"{f.relative_to(root)} (last {len(lines)} lines):\n" + "\n".join(lines))
        except Exception as e:                      # noqa: BLE001
            parts.append(f"run files: (failed: {e!r})")
    text = "\n\n".join(parts)
    return text if len(text) <= 12000 else text[:12000] + "\n(cut at 12000 characters)"


class Signals(unittest.TestCase):
    def setup_tree(self, lock, **extra):
        temp = tempfile.mkdtemp(prefix="play-signals-")
        self.addCleanup(shutil.rmtree, temp, True)
        root = pathlib.Path(temp)
        tools = root / "tools"
        tools.mkdir()
        (root / "greenfield/tools/loud").mkdir(parents=True)
        for name in ("play.sh", "lib.sh", "lock.sh", "hangcatch.sh"):
            shutil.copy2(ROOT / "tools" / name, tools / name)
        (root / "greenfield/tools/frec").mkdir(parents=True)
        shutil.copy2(ROOT / "greenfield/tools/frec/schedsamp.py", root / "greenfield/tools/frec/schedsamp.py")
        shutil.copy2(ROOT / "tools/save.sh", tools / "save-real.sh")
        (tools / "save.sh").write_text(SAVE_WRAP)
        (tools / "store-warm.sh").write_text(
            "#!/bin/bash\n[ -z \"${STUB_WARM_FAIL:-}\" ] || { echo \"vk-store: no device\"; exit 1; }\n"
            "[ -z \"${STUB_WARM_KEY:-}\" ] || echo \"vk-store warm: 5 shaders wanted, 0 without a container, "
            "5 already translated, into tr-$STUB_WARM_KEY\"\n")
        stub = root / "stub"
        stub.mkdir()
        (root / "greenfield/tools/loud/loud-summary.py").write_text(
            "#!/usr/bin/env python3\nimport os\nopen(os.path.join(os.environ['STUBDIR'], 'loud.ran'), 'w').close()\n"
            "print('loud summary')\n")
        (tools / "proton-run.sh").write_text(STUB)
        for path in (tools / "save.sh", tools / "store-warm.sh", tools / "proton-run.sh",
                     root / "greenfield/tools/loud/loud-summary.py"):
            path.chmod(0o755)
        bin_dir = root / "bin"
        bin_dir.mkdir()
        for name in ("victory.exe", "libvkback_unix.so", "rect-gs"):
            (bin_dir / name).touch()
        (bin_dir / "translate-dir").mkdir()
        game = root / "game"
        game.mkdir()
        (game / "title.exe").touch()
        proton = root / "proton/files/bin"
        proton.mkdir(parents=True)
        (proton / "wineserver").write_text(WINESERVER)
        (proton / "wineserver").chmod(0o755)
        data = root / "data"
        (data / "vkback").mkdir(parents=True)
        (data / "vkback/dxil-probe").touch()
        # the saves: "home" in the prefix before the run, "scene" stored as the run's VKTORY_SAVE
        saves = root / f"prefix/pfx/drive_c/users/steamuser/AppData/Local/victory/data/{TITLE_ID}/saves"
        saves.mkdir(parents=True)
        (saves / "slot").write_text("home\n")
        (data / "saves-backup/scene").mkdir(parents=True)
        (data / "saves-backup/scene/slot").write_text("scene\n")
        config = root / "vktory.conf"
        config.write_text(
            f"VKTORY_GAME_DIR={game}\nVKTORY_TITLE_EXE=title.exe\n"
            f"VKTORY_PROTON={root / 'proton'}\nVKTORY_DATA={data}\n"
            f"VKTORY_PREFIX={root / 'prefix'}\nVKTORY_RUNS={data / 'runs'}\n"
            f"VKTORY_BIN={bin_dir}\nVKTORY_JOBS=1\nVKTORY_LOCK={1 if lock else 0}\n"
        )
        env = os.environ.copy()
        for k in ("RUN_SECS", "WORLD_AT", "VKB_DXIL_PROBE", "HANG_CATCH", "HANG_SCHED", "D", "EXTRA_ENV",
                  "VKTORY_CONSOLE", "LOUD_ISSUES", "STUB_EXIT", "STUB_STUBBORN", "STUB_WS_NOKILL",
                  "STUB_SLOW_RESTORE", "MEASURE", "RUN_WAIT_SECS", "STORE_WARM", "MESA_SHADER_CACHE_MAX_SIZE",
                  "STUB_WORLD", "STUB_RUN_KEY", "STUB_WARM_KEY", "STUB_WARM_FAIL"):
            env.pop(k, None)
        # A warm step that names its key, unless a test says otherwise (STUB_WARM_KEY="": a line without one).
        env["STUB_WARM_KEY"] = "00000000000000aa"
        env.update(VKTORY_CONFIG=str(config), AUTOPRESS="0", VKTORY_LOCK="1" if lock else "0", VKTORY_SAVE="scene",
                   VKTORY_LOCK_DIR=str(root / "locks"), STUBDIR=str(stub),
                   MESA_SHADER_CACHE_DIR=str(root / "mesa"))      # empty: play.sh measures its size at start
        env.update(extra)
        return root, data, saves, stub, env

    def start(self, root, env, stdin=subprocess.DEVNULL):
        p = subprocess.Popen(["bash", str(root / "tools/play.sh")], cwd=root, env=env, text=True, stdin=stdin,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True,
                             preexec_fn=signals_at_default)
        self.addCleanup(self.reap, p)
        return p

    def reap(self, p):
        if p.poll() is None:
            os.killpg(p.pid, signal.SIGKILL)
        self.session_left(p, wait=0)
        try:
            p.communicate(timeout=5)
        except (ValueError, subprocess.TimeoutExpired):
            p.wait()

    def leftovers(self, stub):
        left = []
        for f in ("game.pid", "game-sleep.pid"):
            path = stub / f
            if path.exists():
                pid = int(path.read_text())
                if alive(pid):
                    left.append(pid)
                    os.kill(pid, signal.SIGKILL)
        return left

    def helpers_left(self, root):
        """hangcatch.sh / schedsamp.py processes of this tree still running (killed, and returned)."""
        left = []
        marks = (str(root / "tools/hangcatch.sh"), str(root / "greenfield/tools/frec/schedsamp.py"))
        for proc in pathlib.Path("/proc").iterdir():
            if not proc.name.isdigit():
                continue
            try:
                cmd = (proc / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace")
            except OSError:
                continue
            if any(m in cmd for m in marks) and alive(int(proc.name)):
                left.append(cmd.strip())
                try:
                    os.kill(int(proc.name), signal.SIGKILL)
                except OSError:
                    pass
        return left

    def session_left(self, p, wait=3):
        """Processes of play.sh's session still there after `wait` s (killed, and returned): its run_limit and
        autopress shells write to files, so nothing else notices one that outlives the run."""
        end = time.monotonic() + wait
        while True:
            left = {}
            for proc in pathlib.Path("/proc").iterdir():
                if not proc.name.isdigit():
                    continue
                try:
                    state, _, _, session = (proc / "stat").read_text().rpartition(")")[2].split()[:4]
                    if int(session) == p.pid and state != "Z" and int(proc.name) != p.pid:
                        left[int(proc.name)] = (proc / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace").strip()
                except (OSError, ValueError):
                    continue
            if not left or time.monotonic() >= end:
                break
            time.sleep(0.1)
        for pid in left:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        return list(left.values())

    def wait_up(self, p, stub, flag="game.pid"):
        for _ in range(300):
            if (stub / flag).exists():
                time.sleep(0.2)          # let the title's own setup (its sleep) start
                return
            if p.poll() is not None:
                self.fail("play.sh ended before the stub was up")
            time.sleep(0.05)
        self.fail(f"the stub never wrote {flag}")

    def finish(self, p, timeout=30, reader_gone=False, root=None):
        try:
            if reader_gone:
                p.wait(timeout=timeout)
                return ""
            out, _ = p.communicate(timeout=timeout)
            return out
        except subprocess.TimeoutExpired as e:
            self.fail(f"play.sh did not return within {timeout} s of the signal\n" + snapshot(p, root, e.output))

    def check_end(self, p, root, data, saves, stub, rc, signalled, lock, timeout=30, reader_gone=False,
                  title_started=True, helpers=False):
        out = self.finish(p, timeout, reader_gone, root)
        self.assertEqual(p.returncode, rc, out)
        runs = list((data / "runs").iterdir())
        self.assertEqual(len(runs), 1, out)
        run = runs[0]
        log = (run / "log.txt").read_text(errors="replace")
        end = (run / "play-end.txt").read_text(errors="replace") if (run / "play-end.txt").exists() else ""
        self.assertEqual(re.findall(r"^EXIT [0-9]+$", log, re.M), [f"EXIT {rc}"], log + out + end)
        ws = (stub / "wineserver.log").read_text() if (stub / "wineserver.log").exists() else ""
        if title_started:
            self.assertIn("k held=", ws, "wineserver -k never ran")
            if lock:
                self.assertEqual(ws.splitlines()[0], "k held=yes",
                                 "wineserver -k ran after the GPU lock was let go:\n" + ws)
        else:
            self.assertFalse((stub / "game.pid").exists(), "a title was started after a signal in the save step")
        if lock:
            holder = root / "locks/gpu.holder"
            self.assertEqual(holder.read_text() if holder.exists() else "", "", "gpu.holder still filled")
            free = subprocess.run(["flock", "-n", str(root / "locks/gpu.lock"), "true"]).returncode
            self.assertEqual(free, 0, "the GPU lock is still held after play.sh returned")
        self.assertEqual((saves / "slot").read_text(), "home\n", "the saves from before the run are not back")
        self.assertEqual(list((data / "saves-backup").glob("before-run-*")), [], "a before-run copy is left")
        self.assertTrue((stub / "loud.ran").exists(), "loud-summary did not run")
        self.assertEqual(self.leftovers(stub), [], "a stub title process outlived play.sh")
        self.assertEqual(self.helpers_left(root), [], "a helper (hangcatch.sh, schedsamp.py) outlived play.sh")
        self.assertEqual(self.session_left(p), [], "a process of the run outlived play.sh")
        if not helpers:
            for f in ("hangcatch.txt", "schedsamp.txt"):
                self.assertFalse((run / f).exists(), f"{f} exists with HANG_CATCH and HANG_SCHED off")
        if signalled:
            self.assertTrue(end.startswith("SIG"), "no play-end.txt after a signal: " + out)
            if not reader_gone:
                self.assertIn("play.sh: SIG", out)
        else:
            self.assertNotIn("play.sh: SIG", out)
            self.assertEqual(end, "", "play-end.txt written although no signal came")
        return out, end, run

    def send(self, p, sig, group):
        if group:
            os.killpg(p.pid, sig)
        else:
            os.kill(p.pid, sig)

    def test_signals(self):
        cases = (
            # (signal, to the whole group?, expected rc)
            (signal.SIGTERM, False, 143),     # gamescope ends its own child only
            (signal.SIGTERM, True, 143),      # the queue stopping, a group kill
            (signal.SIGHUP, True, 129),       # the terminal closed
            (signal.SIGINT, True, 143),       # Ctrl-C: the shells play.sh starts in the background ignore INT (bash
                                              # does that for background commands), so play.sh passes it on as TERM
        )
        for lock in (False, True):
            for sig, group, rc in cases:
                with self.subTest(lock=lock, sig=sig.name, group=group):
                    root, data, saves, stub, env = self.setup_tree(lock)
                    p = self.start(root, env)
                    self.wait_up(p, stub)
                    self.send(p, sig, group)
                    self.check_end(p, root, data, saves, stub, rc, True, lock)

    def test_timed_run(self):
        # RUN_SECS: timeout(1) puts the title in its own process group, so a group signal does not reach it
        for group in (False, True):
            with self.subTest(group=group):
                root, data, saves, stub, env = self.setup_tree(True, RUN_SECS="600")
                p = self.start(root, env)
                self.wait_up(p, stub)
                self.send(p, signal.SIGTERM, group)
                self.check_end(p, root, data, saves, stub, 143, True, True)

    def test_run_secs_counts_from_the_world(self):
        # the world shows 4 s after launch; RUN_SECS=3 is counted from there, so the start takes nothing from it
        for lock in (False, True):
            with self.subTest(lock=lock):
                root, data, saves, stub, env = self.setup_tree(lock, RUN_SECS="3", RUN_WAIT_SECS="60", STUB_WORLD="4")
                t0 = time.monotonic()
                p = self.start(root, env)
                _, _, run = self.check_end(p, root, data, saves, stub, 124, False, lock, timeout=60)
                self.assertGreaterEqual(time.monotonic() - t0, 6.0, "ended before the world had its RUN_SECS")
                said = (run / "run-secs.txt").read_text()
                self.assertRegex(said, r"(?m)^world at .*the run ends at \+3 s from there$")
                self.assertRegex(said, r"(?m)^ended: 3 s after world entry")

    def test_no_world_ends_the_run(self):
        root, data, saves, stub, env = self.setup_tree(True, RUN_SECS="600", RUN_WAIT_SECS="2")
        p = self.start(root, env)
        _, _, run = self.check_end(p, root, data, saves, stub, 124, False, True)
        self.assertEqual((run / "run-secs.txt").read_text(), "ended: no world 2 s after launch (RUN_WAIT_SECS)\n")

    def test_bad_limits_are_refused(self):
        for name, value in (("RUN_SECS", "2m"), ("RUN_WAIT_SECS", "0"), ("RUN_WAIT_SECS", "x")):
            with self.subTest(name=name, value=value):
                root, data, _, stub, env = self.setup_tree(False, **{name: value})
                p = self.start(root, env)
                out = self.finish(p, root=root)
                self.assertEqual(p.returncode, 2, out)
                self.assertIn(f"{name}={value}", out)
                self.assertFalse((stub / "game.pid").exists(), "the title was started with a bad limit")

    def test_mesa_folder_not_there_yet(self):
        # the first run ever, or a run with a fresh MESA_SHADER_CACHE_DIR: play.sh ended here without a word
        root, data, _, _, env = self.setup_tree(False, STUB_EXIT="0")
        env["MESA_SHADER_CACHE_DIR"] = str(root / "not" / "there")
        p = self.start(root, env)
        out = self.finish(p, root=root)
        self.assertEqual(p.returncode, 0, out)
        run, = (data / "runs").iterdir()
        self.assertRegex((run / "mesa-cache.txt").read_text(), r"(?m)^Mesa shader cache: [0-9]+ GB free on its disk$")

    def test_warm_key(self):
        a, b = "0123456789abcdef", "fedcba9876543210"
        for warm, run_key, title, want, says in (
            (a, b, "0", 3, f"COLD: warm key tr-{a} != run key tr-{b}"),
            (a, a, "0", 0, f"warm key tr-{a} = run key tr-{a}"),
            (a, b, "5", 5, "COLD: "),                # a run that failed keeps its own status
        ):
            with self.subTest(run_key=run_key, title=title):
                root, data, _, _, env = self.setup_tree(False, STUB_WARM_KEY=warm, STUB_RUN_KEY=run_key, STUB_EXIT=title)
                p = self.start(root, env)
                out = self.finish(p, root=root)
                self.assertEqual(p.returncode, want, out)
                run, = (data / "runs").iterdir()
                self.assertTrue((run / "warm-key.txt").read_text().startswith(says), (run / "warm-key.txt").read_text())
                self.assertRegex((run / "log.txt").read_text(), rf"(?m)^EXIT {title}$")     # EXIT is the title's own
        # a timed run that ran its time, cold: 3, not 124
        root, data, _, _, env = self.setup_tree(False, STUB_WARM_KEY=a, STUB_RUN_KEY=b, RUN_SECS="1", STUB_WORLD="1")
        p = self.start(root, env)
        out = self.finish(p, root=root)
        self.assertEqual(p.returncode, 3, out)
        run, = (data / "runs").iterdir()
        self.assertRegex((run / "log.txt").read_text(), r"(?m)^EXIT 124$")
        # a signal: its 128+N stays, and the check's line goes to play-end.txt
        root, data, saves, stub, env = self.setup_tree(False, STUB_WARM_KEY=a, STUB_RUN_KEY=b)
        p = self.start(root, env)
        self.wait_up(p, stub)
        self.send(p, signal.SIGTERM, False)
        _, end, _ = self.check_end(p, root, data, saves, stub, 143, True, False)
        self.assertIn("COLD: ", end)

    def test_not_warmed(self):
        """Fable M1 (12-15): a run whose warm step failed or named no key ends with 3, like a cold one, with its
        own first word; STORE_WARM=0 is no failure, and a title's own failure or a signal keeps its status."""
        for name, extra, want, says in (
            ("warm step failed", dict(STUB_WARM_FAIL="1", STUB_WARM_KEY="", STUB_EXIT="0"), 3, "NOT WARMED: "),
            ("no key in its line", dict(STUB_WARM_KEY="", STUB_EXIT="0"), 3, "NOT WARMED: "),
            ("STORE_WARM=0", dict(STORE_WARM="0", STUB_WARM_KEY="", STUB_EXIT="0"), 0, "warm key: none (STORE_WARM=0)"),
            ("title failed", dict(STUB_WARM_KEY="", STUB_EXIT="5"), 5, "NOT WARMED: "),
        ):
            with self.subTest(name):
                root, data, _, _, env = self.setup_tree(False, **extra)
                p = self.start(root, env)
                out = self.finish(p, root=root)
                self.assertEqual(p.returncode, want, out)
                run, = (data / "runs").iterdir()
                self.assertTrue((run / "warm-key.txt").read_text().startswith(says), (run / "warm-key.txt").read_text())
        # a timed run that ran its time, not warmed: 3, not 124
        root, data, _, _, env = self.setup_tree(False, STUB_WARM_KEY="", RUN_SECS="1", STUB_WORLD="1")
        p = self.start(root, env)
        out = self.finish(p, root=root)
        self.assertEqual(p.returncode, 3, out)
        run, = (data / "runs").iterdir()
        self.assertRegex((run / "log.txt").read_text(), r"(?m)^EXIT 124$")
        # a signal: its 128+N stays, and the check's line goes to play-end.txt
        root, data, saves, stub, env = self.setup_tree(False, STUB_WARM_KEY="")
        p = self.start(root, env)
        self.wait_up(p, stub)
        self.send(p, signal.SIGTERM, False)
        _, end, _ = self.check_end(p, root, data, saves, stub, 143, True, False)
        self.assertIn("NOT WARMED: ", end)

    def test_reader_gone(self):
        root, data, saves, stub, env = self.setup_tree(True)
        p = self.start(root, env)
        self.wait_up(p, stub)
        p.stdout.close()                        # the caller (abba.py's pipe) died first
        self.send(p, signal.SIGTERM, True)
        _, end, _ = self.check_end(p, root, data, saves, stub, 143, True, True, reader_gone=True)
        self.assertIn("loud summary", end, "loud-summary's output did not go to play-end.txt")

    def test_signal_during_save_step(self):
        for lock in (False, True):
            with self.subTest(lock=lock):
                root, data, saves, stub, env = self.setup_tree(lock, STUB_SLOW_RESTORE="1")
                p = self.start(root, env)
                self.wait_up(p, stub, flag="restoring")
                self.send(p, signal.SIGTERM, False)
                _, end, _ = self.check_end(p, root, data, saves, stub, 143, True, lock, title_started=False)
                self.assertIn("before the title started", end)

    def test_two_terms(self):
        root, data, saves, stub, env = self.setup_tree(True)
        p = self.start(root, env)
        self.wait_up(p, stub)
        self.send(p, signal.SIGTERM, True)
        time.sleep(0.3)
        self.send(p, signal.SIGTERM, True)
        self.check_end(p, root, data, saves, stub, 143, True, True)

    def test_stubborn_title(self):
        # a title that ignores TERM under a wineserver that ends nothing: the 5 s, 20 s and 25 s steps end it
        for limits in ({}, {"RUN_SECS": "600", "RUN_WAIT_SECS": "5"}):
            with self.subTest(limits=limits):
                root, data, saves, stub, env = self.setup_tree(False, STUB_STUBBORN="1", STUB_WS_NOKILL="1", **limits)
                p = self.start(root, env)
                self.wait_up(p, stub)
                self.send(p, signal.SIGTERM, False)
                _, end, run = self.check_end(p, root, data, saves, stub, 143, True, False, timeout=45)
                for step in ("still running at 5 s", "still running at 20 s", "still running at 25 s"):
                    self.assertIn(step, end)
                self.assertGreaterEqual((stub / "wineserver.log").read_text().count("k held="), 3)
                if limits:          # the limit runs out meanwhile: the signal ends this run, not its limit
                    self.assertNotIn("ended:", (run / "run-secs.txt").read_text())

    def test_stdin_kept(self):
        for lock in (False, True):
            with self.subTest(lock=lock):
                root, data, saves, stub, env = self.setup_tree(lock, STUB_EXIT="0")
                given = root / "stdin.txt"
                given.write_text("x\n")
                with open(given) as f:
                    p = self.start(root, env, stdin=f)
                    self.check_end(p, root, data, saves, stub, 0, False, lock)
                self.assertEqual((stub / "stdin").read_text().strip(), str(given))

    def test_title_ends_by_itself(self):
        for lock in (False, True):
            with self.subTest(lock=lock):
                root, data, saves, stub, env = self.setup_tree(lock, STUB_EXIT="3")
                p = self.start(root, env)
                self.check_end(p, root, data, saves, stub, 3, False, lock)

    def test_helpers_end_by_themselves(self):
        # H1: the real catcher and sampler see the EXIT line and end; play.sh waits for them, then stops the rest
        for lock in (False, True):
            with self.subTest(lock=lock):
                root, data, saves, stub, env = self.setup_tree(lock, HANG_CATCH="1", HANG_SCHED="1", STUB_EXIT="7")
                p = self.start(root, env)
                _, _, run = self.check_end(p, root, data, saves, stub, 7, False, lock, helpers=True)
                catch = (run / "hangcatch.txt").read_text().strip().splitlines()
                self.assertTrue(catch and "no hang seen" in catch[-1], "hangcatch.txt: " + "\n".join(catch))
                self.assertTrue((run / "schedsamp.txt").exists(), "schedsamp.py was not started")
                self.assertEqual((run / "schedsamp.txt").read_text(), "", "schedsamp.py wrote a note or an error")

    def test_helper_that_does_not_end_is_stopped(self):
        # H2: a catcher that never reads EXIT is stopped after the 5 s grace, before the last wineserver -k
        root, data, saves, stub, env = self.setup_tree(False, HANG_CATCH="1", STUB_EXIT="7")
        (root / "tools/hangcatch.sh").write_text(CATCH_STUB)
        (root / "tools/hangcatch.sh").chmod(0o755)
        p = self.start(root, env)
        self.wait_up(p, stub, flag="catch.pid")
        catch_pid = int((stub / "catch.pid").read_text())
        self.check_end(p, root, data, saves, stub, 7, False, False, timeout=15, helpers=True)
        self.assertFalse(alive(catch_pid), "the catcher stub outlived play.sh")
        at_k = (stub / "catch-at-k.log").read_text().split()
        self.assertTrue(at_k, "wineserver -k never noted the catcher")
        self.assertEqual(at_k[-1], "gone", "the last wineserver -k ran while the catcher still ran: " + " ".join(at_k))

    def test_signal_with_helpers_on(self):
        # H3: the gate form (RUN_SECS, lock, both helpers) ended by TERM to play.sh alone, then to its whole group
        for group in (False, True):
            with self.subTest(group=group):
                root, data, saves, stub, env = self.setup_tree(True, RUN_SECS="600", HANG_CATCH="1", HANG_SCHED="1")
                p = self.start(root, env)
                self.wait_up(p, stub)
                self.send(p, signal.SIGTERM, group)
                _, _, run = self.check_end(p, root, data, saves, stub, 143, True, True, helpers=True)
                if not group:   # a group TERM ends the catcher itself (seen in T169c), so it may write no end line
                    catch = (run / "hangcatch.txt").read_text().strip().splitlines()
                    self.assertTrue(catch and "no hang seen" in catch[-1], "hangcatch.txt: " + "\n".join(catch))

    def test_lock_build_alone(self):
        temp = pathlib.Path(tempfile.mkdtemp(prefix="lock-build-"))
        self.addCleanup(shutil.rmtree, temp, True)
        (temp / "lib.sh").write_text("")
        shutil.copy2(ROOT / "tools/lock.sh", temp / "lock.sh")
        cmd = temp / "cmd.sh"
        # its child gets INT back as a build's children have it (bash starts `&` commands with INT ignored)
        cmd.write_text("#!/bin/bash\n[ -n \"${CMD_EXIT:-}\" ] && exit \"$CMD_EXIT\"\n"
                       "( trap - INT; exec /bin/sleep 600 ) & echo $! > \"$(dirname \"$0\")/sleep.pid\"\nwait\n")
        cmd.chmod(0o755)
        env = dict(os.environ, VKTORY_LOCK_DIR=str(temp / "locks"))
        env.pop("CMD_EXIT", None)
        # a group Ctrl-C ends the whole command tree, and the lock is free afterwards
        p = subprocess.Popen(["bash", str(temp / "lock.sh"), "build", "t", str(cmd)], env=env,
                             start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                             preexec_fn=signals_at_default)
        self.addCleanup(lambda: p.poll() is None and os.killpg(p.pid, signal.SIGKILL))
        for _ in range(200):
            if (temp / "sleep.pid").exists():
                break
            time.sleep(0.05)
        self.assertTrue((temp / "sleep.pid").exists(), "the command under the lock never started")
        sleep_pid = int((temp / "sleep.pid").read_text())
        os.killpg(p.pid, signal.SIGINT)
        try:
            p.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.fail("lock.sh build did not return after a group Ctrl-C")
        time.sleep(0.2)
        still = alive(sleep_pid)
        if still:
            os.kill(sleep_pid, signal.SIGKILL)
        self.assertFalse(still, "a child of the locked command outlived a group Ctrl-C")
        self.assertEqual((temp / "locks/build.holder").read_text(), "")
        # the command's own status passes through
        r = subprocess.run(["bash", str(temp / "lock.sh"), "build", "t", str(cmd)], env=dict(env, CMD_EXIT="7"),
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
        self.assertEqual(r.returncode, 7)

    def test_snapshot_on_timeout(self):
        # The timeout path itself, so it runs in every CI run: a shell that never returns, with a sleeping child that
        # keeps the stdout pipe, started the way start() starts play.sh (own session, stdout a pipe).
        sh = ("echo before-the-timeout; /bin/sleep 600 & echo $! > \"$1/child.pid\"; wait")
        tmp = pathlib.Path(tempfile.mkdtemp(prefix="play-signals-snap-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        p = subprocess.Popen(["bash", "-c", sh, "snap", str(tmp)], text=True, stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True,
                             preexec_fn=signals_at_default)
        self.addCleanup(self.reap, p)
        for _ in range(200):
            if (tmp / "child.pid").exists() and (tmp / "child.pid").read_text().strip():
                break
            time.sleep(0.05)
        child = (tmp / "child.pid").read_text().strip()
        inode = os.fstat(p.stdout.fileno()).st_ino
        t0 = time.monotonic()
        with self.assertRaises(AssertionError) as cm:
            self.finish(p, 1, False, tmp)
        took = time.monotonic() - t0
        msg = str(cm.exception)
        self.assertIn("did not return within 1 s", msg)
        self.assertIn("before-the-timeout", msg, "the output read so far is missing")
        self.assertRegex(msg, rf"(?m)^\s*{child}\s", "the child is not in the process list")
        self.assertIn("SigCgt:", msg)
        self.assertIn(f"pipe:[{inode}]", msg.split("open files", 1)[-1], "no fd link shows the test's pipe")
        self.assertIn(f"from pipe:[{inode}]", msg)
        self.assertLess(took, 1 + 5, f"the snapshot took {took - 1:.1f} s")
        # a root with no run folder: text, no exception
        self.assertIsInstance(snapshot(p, tmp / "nothing-here"), str)


if __name__ == "__main__":
    unittest.main()

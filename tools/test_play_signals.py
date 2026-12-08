#!/usr/bin/env python3
"""Offline check that play.sh ends a run cleanly when it is signalled while the title runs.

An owner closing gamescope (Alt+F4), a closed terminal, Ctrl-C or the queue stopping sends TERM, HUP or INT to
play.sh, to its whole process group, or both. Before 2026-12-08 the shell running the title died at once: no EXIT
line in log.txt and no `wineserver -k`, so Wine processes (winedevice.exe) outlived every such session; lock.sh died
too and let the GPU lock go while the run still ended. Each case here starts play.sh in a session of its own with a
stub title (a script that runs until it is killed), a stub wineserver whose -k ends that title and notes whether the
GPU lock was held at that moment, the real save.sh (VKTORY_SAVE set) and the real lock.sh (with VKTORY_LOCK=1). Then
it sends the signal and checks:
- play.sh returns 128+N;
- log.txt has one EXIT line, EXIT 128+N;
- wineserver -k ran, and with the lock on, while the GPU lock was still held;
- the saves from before the run are back and no before-run-* copy is left;
- loud-summary ran;
- no stub title process is left.
A title that ends by itself still gives its own rc and no signal line. Run: python3 -I tools/test_play_signals.py
(about 40 s; it starts no game and uses no GPU)."""

import os
import pathlib
import re
import shutil
import signal
import subprocess
import tempfile
import time
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
TITLE_ID = "7952987A"

# The stub title: notes its pid and its sleep's pid, then runs until it is killed (or, with STUB_EXIT, ends by itself).
STUB = (
    "#!/bin/bash\n"
    "echo 'title up'\n"
    "echo $$ > \"$STUBDIR/game.pid\"\n"
    "if [ -n \"${STUB_EXIT:-}\" ]; then /bin/sleep 1; exit \"$STUB_EXIT\"; fi\n"
    "/bin/sleep 600 & echo $! > \"$STUBDIR/game-sleep.pid\"\n"
    "wait\n"
)
# The stub wineserver: -k ends the stub title (as the real one ends every Wine process of the prefix) after noting
# whether the GPU lock is held then.
WINESERVER = (
    "#!/bin/bash\n"
    "[ \"${1:-}\" = -k ] || exit 0\n"
    "held=n/a\n"
    "if [ -e \"$VKTORY_LOCK_DIR/gpu.lock\" ]; then\n"
    "  if /usr/bin/flock -n \"$VKTORY_LOCK_DIR/gpu.lock\" true; then held=no; else held=yes; fi\n"
    "fi\n"
    "echo \"k held=$held\" >> \"$STUBDIR/wineserver.log\"\n"
    "for f in game-sleep.pid game.pid; do [ -f \"$STUBDIR/$f\" ] && kill -TERM \"$(cat \"$STUBDIR/$f\")\" 2>/dev/null; done\n"
    "/bin/sleep 0.3\n"
    "exit 0\n"
)


def alive(pid):
    try:
        with open(f"/proc/{pid}/stat", "rb") as f:
            return b") Z " not in f.read()
    except OSError:
        return False


class Signals(unittest.TestCase):
    def setup_tree(self, lock):
        temp = tempfile.mkdtemp(prefix="play-signals-")
        self.addCleanup(shutil.rmtree, temp, True)
        root = pathlib.Path(temp)
        tools = root / "tools"
        tools.mkdir()
        (root / "greenfield/tools/loud").mkdir(parents=True)
        for name in ("play.sh", "lib.sh", "save.sh", "lock.sh"):
            shutil.copy2(ROOT / "tools" / name, tools / name)
        (tools / "store-warm.sh").write_text("#!/bin/bash\nexit 0\n")
        stub = root / "stub"
        stub.mkdir()
        (root / "greenfield/tools/loud/loud-summary.py").write_text(
            "#!/usr/bin/env python3\nimport os\nopen(os.path.join(os.environ['STUBDIR'], 'loud.ran'), 'w').close()\n")
        (tools / "proton-run.sh").write_text(STUB)
        for path in (tools / "store-warm.sh", tools / "proton-run.sh", root / "greenfield/tools/loud/loud-summary.py"):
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
                  "VKTORY_CONSOLE", "LOUD_ISSUES", "STUB_EXIT", "MEASURE"):
            env.pop(k, None)
        env.update(VKTORY_CONFIG=str(config), AUTOPRESS="0", VKTORY_LOCK="1" if lock else "0", VKTORY_SAVE="scene",
                   VKTORY_LOCK_DIR=str(root / "locks"), STUBDIR=str(stub))
        return root, data, saves, stub, env

    def start(self, root, env):
        p = subprocess.Popen(["bash", str(root / "tools/play.sh")], cwd=root, env=env, text=True,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
        self.addCleanup(self.reap, p)
        return p

    def reap(self, p):
        if p.poll() is None:
            os.killpg(p.pid, signal.SIGKILL)
        p.communicate()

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

    def check_end(self, p, data, saves, stub, rc, signalled, lock):
        try:
            out, _ = p.communicate(timeout=30)
        except subprocess.TimeoutExpired:
            self.fail("play.sh did not return within 30 s of the signal")
        self.assertEqual(p.returncode, rc, out)
        runs = list((data / "runs").iterdir())
        self.assertEqual(len(runs), 1, out)
        log = (runs[0] / "log.txt").read_text(errors="replace")
        self.assertEqual(re.findall(r"^EXIT [0-9]+$", log, re.M), [f"EXIT {rc}"], log + out)
        ws = (stub / "wineserver.log").read_text() if (stub / "wineserver.log").exists() else ""
        self.assertIn("k held=", ws, "wineserver -k never ran")
        if lock:
            first = ws.splitlines()[0]
            self.assertEqual(first, "k held=yes", "wineserver -k ran after the GPU lock was let go:\n" + ws)
        self.assertEqual((saves / "slot").read_text(), "home\n", "the saves from before the run are not back")
        self.assertEqual(list((data / "saves-backup").glob("before-run-*")), [], "a before-run copy is left")
        self.assertTrue((stub / "loud.ran").exists(), "loud-summary did not run")
        self.assertEqual(self.leftovers(stub), [], "a stub title process outlived play.sh")
        self.assertEqual("play.sh: SIG" in out, signalled, out)

    def wait_up(self, p, stub):
        for _ in range(300):
            if (stub / "game-sleep.pid").exists():
                return
            if p.poll() is not None:
                self.fail("play.sh ended before the stub title was up: " + p.communicate()[0])
            time.sleep(0.05)
        self.fail("the stub title never came up")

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
                    if group:
                        os.killpg(p.pid, sig)
                    else:
                        os.kill(p.pid, sig)
                    self.check_end(p, data, saves, stub, rc, True, lock)

    def test_title_ends_by_itself(self):
        for lock in (False, True):
            with self.subTest(lock=lock):
                root, data, saves, stub, env = self.setup_tree(lock)
                env["STUB_EXIT"] = "3"
                p = self.start(root, env)
                self.check_end(p, data, saves, stub, 3, False, lock)


if __name__ == "__main__":
    unittest.main()

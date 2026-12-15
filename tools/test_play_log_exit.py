#!/usr/bin/env python3
"""Offline check that play.sh's EXIT line survives late writes to log.txt.

gamescope's reaper outlives the title and writes its shutdown lines after play.sh has appended "EXIT <rc>". With
log.txt opened by '>' those late writes land at the inherited offset, on top of the EXIT line; with the file
truncated once and opened by '>>' they land after it. The stub launcher here leaves a background writer that writes
one late line to stdout and one to stderr, after the launcher has ended and after play.sh has written EXIT. Each
case runs on both launcher paths: no RUN_SECS, and RUN_SECS through timeout(1), once where the launcher exits by
itself and once where play.sh ends it through timeout (EXIT 124; no world shows here, so RUN_WAIT_SECS ends it). The same harness run on the old '>' form must lose EXIT, which
shows the test can see the bug."""

import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import time
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
PLAY = ROOT / "tools" / "play.sh"
LATE_OUT = "Parent of gamescopereaper was killed\n"
LATE_ERR = "Primary child shut down!\n"
TRUNCATE = '    : > "$D/log.txt"\n'
APPEND = '--console "$VKTORY_CONSOLE" >> "$D/log.txt" 2>&1'
# (RUN_SECS, RUN_WAIT_SECS, seconds the launcher stays in the foreground, the rc play.sh must write in EXIT)
CASES = ((None, None, None, 0), ("10", "30", None, 0), ("1", "1", "10", 124))

# The launcher writes a few lines (the last one cut, with no newline, as a killed run leaves it), leaves a writer
# that shares its stdout and stderr, and exits 0 or is killed by timeout. The writer ignores TERM (timeout signals
# the whole process group), waits for play.sh's EXIT line (so it writes after it, as gamescope's reaper does), then
# writes the late lines. late.done holds 1 if it saw EXIT, 0 if it gave up.
STUB = (
    "#!/bin/bash\n"
    "L=$(readlink /proc/$$/fd/1)\n"         # log.txt (found from fd 1, not $D); /proc/self would be the $(...) pipe
    "printf 'title line 1\\ntitle line 2\\ncut line'\n"
    "( trap '' TERM; saw=0\n"
    "  for i in $(seq 1000); do /bin/grep -aq '^EXIT [0-9]' \"$L\" && { saw=1; break; }; /bin/sleep .01; done\n"
    "  if [ $saw = 1 ]; then /bin/sleep .1; printf '" + LATE_OUT.replace("\n", "\\n") + "'; "
    "printf '" + LATE_ERR.replace("\n", "\\n") + "' >&2; fi\n"
    "  echo $saw > \"${L%/*}/late.done\" ) &\n"
    "[ -n \"${STUB_HOLD:-}\" ] && /bin/sleep \"$STUB_HOLD\"\n"
    "exit 0\n"
)


def old_form(text):
    """play.sh as it was before the append fix: no truncation, the game's output opened with '>'."""
    assert text.count(TRUNCATE) == 1, "play.sh no longer truncates log.txt once in run(): update this test"
    assert text.count(APPEND) == 2, "play.sh no longer has two '>>' launcher lines: update this test"
    return text.replace(TRUNCATE, "").replace(APPEND, APPEND.replace(">>", ">"))


class LogExit(unittest.TestCase):
    def run_play(self, play_text, run_secs, wait_secs, hold):
        temp = tempfile.mkdtemp(prefix="play-log-exit-")
        self.addCleanup(shutil.rmtree, temp, True)
        root = pathlib.Path(temp)
        tools = root / "tools"
        tools.mkdir()
        (root / "greenfield/tools/loud").mkdir(parents=True)
        (tools / "play.sh").write_text(play_text)
        shutil.copy2(ROOT / "tools/lib.sh", tools / "lib.sh")
        (tools / "store-warm.sh").write_text("#!/bin/bash\necho 'vk-store warm: 5 shaders wanted, 0 without a container, 5 already translated, into tr-00000000000000aa'\n")
        (root / "greenfield/tools/loud/loud-summary.py").write_text("#!/usr/bin/env python3\nraise SystemExit(0)\n")
        (tools / "proton-run.sh").write_text(STUB)
        for path in (tools / "play.sh", tools / "store-warm.sh", tools / "proton-run.sh",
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
        (proton / "wineserver").write_text("#!/bin/bash\nexit 0\n")
        (proton / "wineserver").chmod(0o755)
        data = root / "data"
        (data / "vkback").mkdir(parents=True)
        (data / "vkback/dxil-probe").touch()
        config = root / "vktory.conf"
        config.write_text(
            f"VKTORY_GAME_DIR={game}\nVKTORY_TITLE_EXE=title.exe\n"
            f"VKTORY_PROTON={root / 'proton'}\nVKTORY_DATA={data}\n"
            f"VKTORY_PREFIX={root / 'prefix'}\nVKTORY_RUNS={data / 'runs'}\n"
            f"VKTORY_BIN={bin_dir}\nVKTORY_JOBS=1\nVKTORY_LOCK=0\n"
        )
        env = os.environ.copy()
        for k in ("RUN_SECS", "RUN_WAIT_SECS", "WORLD_AT", "VKB_DXIL_PROBE", "VKTORY_SAVE", "HANG_CATCH", "HANG_SCHED", "D",
                  "EXTRA_ENV", "VKTORY_CONSOLE", "LOUD_ISSUES", "STUB_HOLD", "STORE_WARM", "MESA_SHADER_CACHE_MAX_SIZE"):
            env.pop(k, None)
        # an empty Mesa cache folder: play.sh measures its size at start
        env.update(VKTORY_CONFIG=str(config), AUTOPRESS="0", VKTORY_LOCK="0",
                   MESA_SHADER_CACHE_DIR=str(root / "mesa"))
        if run_secs is not None:
            env["RUN_SECS"] = run_secs
        if wait_secs is not None:
            env["RUN_WAIT_SECS"] = wait_secs
        if hold is not None:
            env["STUB_HOLD"] = hold
        result = subprocess.run(["bash", str(tools / "play.sh")], cwd=root, env=env, text=True,
                                capture_output=True, timeout=60)
        runs = list((data / "runs").iterdir())
        self.assertEqual(len(runs), 1, result.stdout + result.stderr)
        run_dir = runs[0]
        done = run_dir / "late.done"
        for _ in range(1500):                      # the late writer finishes after play.sh returned
            if done.exists() and done.read_text().strip():
                break
            time.sleep(0.01)
        self.assertTrue(done.exists(), "the late writer never ended")
        self.assertEqual(done.read_text().strip(), "1", "the late writer never saw EXIT, so it wrote nothing")
        return result, (run_dir / "log.txt").read_text(errors="replace")

    def test_exit_line_survives_late_writes(self):
        for run_secs, wait_secs, hold, rc in CASES:
            with self.subTest(run_secs=run_secs, hold=hold):
                result, log = self.run_play(PLAY.read_text(), run_secs, wait_secs, hold)
                self.assertEqual(result.returncode, rc, result.stdout + result.stderr)
                self.assertEqual(re.findall(r"^EXIT [0-9]+$", log, re.M), [f"EXIT {rc}"], log)
                # the cut last line keeps its text and EXIT still starts a line of its own
                self.assertIn("title line 1\ntitle line 2\ncut line\nEXIT", log)
                # the late lines, from stdout and stderr, come after EXIT, so EXIT is not the last line
                exit_at = log.index(f"\nEXIT {rc}\n")
                for late in (LATE_OUT, LATE_ERR):
                    self.assertIn(late, log)
                    self.assertLess(exit_at, log.index(late), log)

    def test_old_form_loses_exit(self):
        old = old_form(PLAY.read_text())
        for run_secs, wait_secs, hold, _ in CASES:
            with self.subTest(run_secs=run_secs, hold=hold):
                _, log = self.run_play(old, run_secs, wait_secs, hold)
                self.assertEqual(re.findall(r"^EXIT [0-9]+$", log, re.M), [], log)


if __name__ == "__main__":
    unittest.main()

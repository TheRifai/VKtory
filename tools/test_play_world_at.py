#!/usr/bin/env python3
"""Offline checks for tools/play.sh's WORLD_AT parser and dispatcher."""

import os
import pathlib
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
PLAY = ROOT / "tools" / "play.sh"


def world_at_functions():
    text = PLAY.read_text()
    start = text.index("# WORLD_AT_FUNCTIONS_BEGIN") + len("# WORLD_AT_FUNCTIONS_BEGIN")
    end = text.index("# WORLD_AT_FUNCTIONS_END", start)
    return text[start:end]


class WorldAt(unittest.TestCase):
    def run_invalid_before_setup(self, value, autopress="1"):
        with tempfile.TemporaryDirectory() as temp:
            config = pathlib.Path(temp) / "vktory.conf"
            config.write_text(
                f"VKTORY_GAME_DIR={temp}/no-title\n"
                "VKTORY_TITLE_EXE=title.exe\n"
                f"VKTORY_PROTON={temp}/no-proton\n"
                f"VKTORY_DATA={temp}/data\n"
                f"VKTORY_PREFIX={temp}/prefix\n"
                f"VKTORY_RUNS={temp}/runs\n"
                f"VKTORY_BIN={temp}/no-bin\n"
                "VKTORY_JOBS=1\nVKTORY_LOCK=0\n"
            )
            env = os.environ.copy()
            env.update(VKTORY_CONFIG=str(config), WORLD_AT=value, AUTOPRESS=autopress)
            result = subprocess.run(
                ["bash", str(PLAY)], cwd=ROOT, env=env, text=True, capture_output=True
            )
            self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
            self.assertIn("world_at:", result.stderr)
            self.assertNotIn("missing victory.exe", result.stderr)
            self.assertFalse((pathlib.Path(temp) / "runs").exists())

    def test_bad_lists_stop_before_build_or_game_setup(self):
        for value in (
            "not-a-time:shot",
            "60",
            "1:",
            "1:unknown",
            "1:burst",
            "1:burst:0",
            "1:shot:frames",
            "1:shot:",
            "1:key:",
            "2:shot;1:shot",
        ):
            with self.subTest(value=value):
                self.run_invalid_before_setup(value)
        self.run_invalid_before_setup("1:shot", autopress="0")
        self.run_invalid_before_setup("", autopress="0")

    def run_world_at(self, mode, temp, world_at):
        run_dir = pathlib.Path(temp) / f"run-{mode}"
        run_dir.mkdir()
        (run_dir / "keys.txt").write_text("")
        shell = f"""set -euo pipefail
{world_at_functions()}
date() {{ printf '0\\n'; }}
sleep() {{ if [ "$1" = 2 ]; then rm -f "$D/shot.req"; fi; }}
export D WORLD_AT VKTORY_LOCK
VKTORY_LOCK={mode}
WORLD_AT={world_at!r}
if [ "$VKTORY_LOCK" = 0 ]; then
    world_at
else
    export -f world_at validate_world_at sleep_world_at stop_world_at_timer date sleep
    bash -c 'set -euo pipefail; world_at'
fi
"""
        return subprocess.run(
            ["bash", "-c", shell],
            cwd=ROOT,
            env={**os.environ, "D": str(run_dir)},
            text=True,
            capture_output=True,
        ), run_dir

    def test_city_key_list_still_works_without_a_lock(self):
        with tempfile.TemporaryDirectory() as temp:
            result, run_dir = self.run_world_at(
                0, temp, "40:key:L 0.5;70:key:J 0.5;100:key:L 1.0"
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(
                (run_dir / "keys.txt").read_text(), "L 0.5\nJ 0.5\nL 1.0\n"
            )

    def test_burst_and_skipped_shot_work_in_fresh_lock_shell(self):
        with tempfile.TemporaryDirectory() as temp:
            result, run_dir = self.run_world_at(1, temp, "0:burst:2;1:shot;2:burst:1")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual((run_dir / "shot.req").read_text(), "1\n")
            self.assertIn("still open; '1:shot' was skipped", result.stdout)
            self.assertIn("shot-1..shot-2.ppm", result.stdout)
            self.assertIn("shot-3..shot-3.ppm", result.stdout)
            self.assertNotIn("shot-4", result.stdout)

    def test_leading_zero_times_are_decimal(self):
        with tempfile.TemporaryDirectory() as temp:
            run_dir = pathlib.Path(temp) / "run"
            run_dir.mkdir()
            (run_dir / "keys.txt").write_text("")
            shell = """set -euo pipefail
{functions}
date() { printf '0\\n'; }
sleep() { :; }
export D WORLD_AT
WORLD_AT='08:key:zero;10:key:ten'
validate_world_at
world_at
""".replace("{functions}", world_at_functions())
            result = subprocess.run(
                ["bash", "-c", shell],
                cwd=ROOT,
                env={**os.environ, "D": str(run_dir)},
                text=True,
                capture_output=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((run_dir / "keys.txt").read_text(), "zero\nten\n")


if __name__ == "__main__":
    unittest.main()

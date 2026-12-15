#!/usr/bin/env python3
"""Offline checks for tools/play.sh's WORLD_AT parser and dispatch paths."""

import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
PLAY = ROOT / "tools" / "play.sh"
INVALID_WORLD_AT = (
    "not-a-time:shot", ";", "60", "1:", "1:unknown", "1:burst",
    "1:burst:0", "1:shot:frames", "1:shot:", "1:key:", "2:shot;1:shot", "1:texcheck:x", "1:texcheck:",
)


def shell_functions():
    text = PLAY.read_text()
    start = text.index("# WORLD_AT_FUNCTIONS_BEGIN") + len("# WORLD_AT_FUNCTIONS_BEGIN")
    end = text.index("# WORLD_AT_FUNCTIONS_END", start)
    return text[start:end]


def locked_exports():
    lines = PLAY.read_text().splitlines()
    wanted = (
        "export -f run autopress world_at sleep_world_at stop_world_at_timer",
        "export -f run_with_save",
    )
    found = [line.strip() for line in lines if line.strip() in wanted]
    if found != list(wanted):
        raise AssertionError(f"play.sh locked function exports changed: {found}")
    return "\n".join(found)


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
        for value in INVALID_WORLD_AT:
            with self.subTest(value=value):
                self.run_invalid_before_setup(value)
        self.run_invalid_before_setup("1:shot", autopress="0")

    def test_bad_lists_are_rejected_by_world_at_in_both_paths(self):
        for mode in (0, 1):
            for value in INVALID_WORLD_AT:
                with self.subTest(mode=mode, value=value), tempfile.TemporaryDirectory() as temp:
                    run_dir = pathlib.Path(temp) / "run"
                    run_dir.mkdir()
                    shell = f"""set -euo pipefail
{shell_functions()}
run() {{ :; }}
autopress() {{ :; }}
run_with_save() {{ :; }}
export D WORLD_AT
WORLD_AT={value!r}
if [ {mode} = 0 ]; then
    world_at
else
{locked_exports()}
    bash -c 'set -euo pipefail; world_at'
fi
"""
                    result = subprocess.run(
                        ["bash", "-c", shell], cwd=ROOT,
                        env={**os.environ, "D": str(run_dir)},
                        text=True, capture_output=True,
                    )
                    self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                    self.assertIn("world_at:", result.stderr)

    def run_world_at(self, mode, temp, value):
        run_dir = pathlib.Path(temp) / f"run-{mode}"
        run_dir.mkdir()
        shell = f"""set -euo pipefail
{shell_functions()}
run() {{ :; }}
autopress() {{ :; }}
run_with_save() {{ :; }}
date() {{ printf '0\\n'; }}
sleep() {{ if [ "$1" = 2 ]; then rm -f "$D/shot.req"; fi; }}
export D WORLD_AT
WORLD_AT={value!r}
if [ {mode} = 0 ]; then
    world_at
else
{locked_exports()}
    export -f date sleep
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

    def test_city_schedule_in_direct_and_locked_function_paths(self):
        for mode in (0, 1):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                result, run_dir = self.run_world_at(
                    mode, temp, "40:key:L 0.5;70:key:J 0.5;100:key:L 1.0"
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(
                    (run_dir / "keys.txt").read_text(), "L 0.5\nJ 0.5\nL 1.0\n"
                )

    def test_burst_and_skipped_shot_in_direct_and_locked_function_paths(self):
        for mode in (0, 1):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                result, run_dir = self.run_world_at(
                    mode, temp, "0:burst:2;1:shot;2:burst:1"
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual((run_dir / "shot.req").read_text(), "1\n")
                self.assertIn("still open; '1:shot' was skipped", result.stdout)
                self.assertIn("shot-1..shot-2.ppm", result.stdout)
                self.assertIn("shot-3..shot-3.ppm", result.stdout)
                self.assertNotIn("shot-4", result.stdout)

    def test_texcheck_in_direct_and_locked_function_paths(self):
        for mode in (0, 1):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                result, run_dir = self.run_world_at(mode, temp, "5:texcheck;6:key:after")
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertTrue((run_dir / "shot.texcheck").exists())
                self.assertEqual((run_dir / "shot.texcheck").read_text(), "")
                # hangcatch.sh disarms on this exact text in autopress.txt
                self.assertIn("texcheck at", result.stdout)
                self.assertEqual((run_dir / "keys.txt").read_text(), "after\n")

    def test_leading_zero_times_are_decimal_in_both_paths(self):
        for mode in (0, 1):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                result, run_dir = self.run_world_at(
                    mode, temp, "08:key:zero;10:key:ten;10:burst:08"
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(
                    (run_dir / "keys.txt").read_text(), "zero\nten\n"
                )
                self.assertEqual((run_dir / "shot.req").read_text(), "8\n")
                self.assertIn("burst of 8", result.stdout)

    def test_equal_times_run_in_list_order_in_direct_and_locked_paths(self):
        for mode in (0, 1):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                result, run_dir = self.run_world_at(
                    mode, temp, "40:key:first;40:key:second;40:shot"
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual((run_dir / "keys.txt").read_text(), "first\nsecond\n")
                self.assertEqual((run_dir / "shot.req").read_text(), "1\n")
                self.assertLess(result.stdout.index("key 'first'"), result.stdout.index("key 'second'"))
                self.assertLess(result.stdout.index("key 'second'"), result.stdout.index("burst of 1"))

    def test_equal_times_pass_preflight_in_direct_and_locked_shells(self):
        for mode in (0, 1):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                shell = f"""set -euo pipefail
{shell_functions()}
run() {{ :; }}
autopress() {{ :; }}
run_with_save() {{ :; }}
export WORLD_AT='40:key:first;40:key:second'
if [ {mode} = 0 ]; then
    world_at check
else
{locked_exports()}
    bash -c 'set -euo pipefail; world_at check'
fi
"""
                result = subprocess.run(
                    ["bash", "-c", shell], cwd=ROOT, text=True, capture_output=True,
                    env={**os.environ, "AUTOPRESS": "1"},
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_run_rechecks_full_list_before_dispatch(self):
        for mode in (0, 1):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                run_dir = pathlib.Path(temp) / "run"
                run_dir.mkdir()
                shell = f"""set -euo pipefail
{shell_functions()}
run() {{ :; }}
autopress() {{ :; }}
run_with_save() {{ :; }}
export D WORLD_AT='2:shot;2:key:ok'
world_at check
WORLD_AT='2:shot;1:key:late'
if [ {mode} = 0 ]; then
    world_at
else
{locked_exports()}
    bash -c 'set -euo pipefail; world_at'
fi
"""
                result = subprocess.run(
                    ["bash", "-c", shell], cwd=ROOT, text=True, capture_output=True,
                    env={**os.environ, "D": str(run_dir), "AUTOPRESS": "1"},
                )
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertIn("time went back", result.stderr)
                self.assertFalse((run_dir / "shot.req").exists())

    def test_stop_timer_with_unset_pid_is_a_noop(self):
        shell = f"""set -euo pipefail
{shell_functions()}
unset WORLD_AT_SLEEP_PID
stop_world_at_timer
"""
        result = subprocess.run(
            ["bash", "-c", shell], cwd=ROOT, text=True, capture_output=True
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_real_locked_play_path_exports_autopress_and_stops_its_timer(self):
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            tools = root / "tools"
            tools.mkdir()
            (root / "greenfield/tools/loud").mkdir(parents=True)
            shutil.copy2(PLAY, tools / "play.sh")
            shutil.copy2(ROOT / "tools/lib.sh", tools / "lib.sh")
            (tools / "store-warm.sh").write_text("#!/bin/bash\necho 'vk-store warm: 5 shaders wanted, 0 without a container, 5 already translated, into tr-00000000000000aa'\n")
            (tools / "lock.sh").write_text(
                "#!/bin/bash\nset -euo pipefail\n"
                "[[ $1 == gpu && $2 == play ]]\nshift 2\nexec \"$@\"\n"
            )
            (root / "greenfield/tools/loud/loud-summary.py").write_text(
                "#!/usr/bin/env python3\nraise SystemExit(0)\n"
            )
            for path in (tools / "store-warm.sh", tools / "lock.sh",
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

            fakebin = root / "fakebin"
            fakebin.mkdir()
            fake_sleep = fakebin / "sleep"
            fake_sleep.write_text(
                "#!/bin/bash\n"
                "printf '%s\\n' \"$1\" >> \"$D/sleep-args\"\n"
                "if [[ $1 =~ ^[0-9]+$ ]] && (( $1 >= 3000 )); then printf '%s\\n' \"$$\" > \"$D/timer.pid.tmp\"; mv -f \"$D/timer.pid.tmp\" \"$D/timer.pid\"; exec /bin/sleep 60; fi\n"
                "exit 0\n"
            )
            fake_sleep.chmod(0o755)
            fake_date = fakebin / "date"
            fake_date.write_text(
                "#!/bin/bash\n"
                "case ${1:-} in\n"
                "  +%s)\n"
                "    count=0; [[ -f $D/date-count ]] && count=$(cat \"$D/date-count\")\n"
                "    next=$((count + 1)); printf '%s\\n' \"$next\" > \"$D/date-count.tmp\"; mv \"$D/date-count.tmp\" \"$D/date-count\"\n"
                "    if [[ $count == 0 ]]; then printf '100\\n'; printf '100\\n' >> \"$D/date-values\"; else printf '101\\n'; printf '101\\n' >> \"$D/date-values\"; fi\n"
                "    ;;\n"
                "  +%Y%m%d-%H%M%S) printf '20261207-120000\\n' ;;\n"
                "  +%T) printf '12:00:00\\n' ;;\n"
                "  *) exec /bin/date \"$@\" ;;\n"
                "esac\n"
            )
            fake_date.chmod(0o755)
            proton_run = tools / "proton-run.sh"
            proton_run.write_text(
                "#!/bin/bash\n"
                "printf ' 1000 draws/frame\\n 1000 draws/frame\\n 1000 draws/frame\\n'\n"
                "for i in {1..500}; do [[ -f $D/timer.pid ]] && exit 0; /bin/sleep .01; done\n"
                "exit 9\n"
            )
            proton_run.chmod(0o755)

            data = root / "data"
            dxil = data / "vkback/dxil-probe"
            dxil.parent.mkdir(parents=True)
            dxil.touch()
            config = root / "vktory.conf"
            config.write_text(
                f"VKTORY_GAME_DIR={game}\nVKTORY_TITLE_EXE=title.exe\n"
                f"VKTORY_PROTON={root / 'proton'}\nVKTORY_DATA={data}\n"
                f"VKTORY_PREFIX={root / 'prefix'}\nVKTORY_RUNS={data / 'runs'}\n"
                f"VKTORY_BIN={bin_dir}\nVKTORY_JOBS=1\nVKTORY_LOCK=1\n"
            )
            env = os.environ.copy()
            env.update(
                VKTORY_CONFIG=str(config), AUTOPRESS="1", WORLD_AT="3600:key:late",
                PATH=f"{fakebin}:{os.environ['PATH']}",
            )
            env.pop("VKB_DXIL_PROBE", None)
            try:
                result = subprocess.run(
                    ["bash", str(tools / "play.sh")], cwd=root, env=env,
                    text=True, capture_output=True, timeout=5,
                )
            except subprocess.TimeoutExpired as e:
                runs = data / "runs"
                snapshot = []
                for run_dir in runs.iterdir() if runs.exists() else ():
                    for name in ("log.txt", "autopress.txt", "timer.pid", "keys.txt",
                                 "date-values", "sleep-args"):
                        path = run_dir / name
                        if path.exists():
                            snapshot.append(f"{name}: {path.read_text(errors='replace')}")
                self.fail(f"locked stub run timed out: {snapshot}; stdout={e.stdout}; stderr={e.stderr}")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            runs = list((data / "runs").iterdir())
            self.assertEqual(len(runs), 1)
            run_dir = runs[0]
            debug = (
                f"date values: {(run_dir / 'date-values').read_text() if (run_dir / 'date-values').exists() else '<missing>'}; "
                f"sleep args: {(run_dir / 'sleep-args').read_text() if (run_dir / 'sleep-args').exists() else '<missing>'}"
            )
            self.assertIn("autopress: in the world", (run_dir / "autopress.txt").read_text(), debug)
            self.assertTrue((run_dir / "timer.pid").exists())
            self.assertEqual((run_dir / "date-values").read_text(), "100\n101\n")
            self.assertIn("3599\n", (run_dir / "sleep-args").read_text())
            self.assertNotIn("late", (run_dir / "keys.txt").read_text())
            timer_pid = int((run_dir / "timer.pid").read_text())
            with self.assertRaises(ProcessLookupError, msg="run exit must stop the pending WORLD_AT timer"):
                os.kill(timer_pid, 0)


if __name__ == "__main__":
    unittest.main()

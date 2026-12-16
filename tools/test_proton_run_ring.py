#!/usr/bin/env python3
"""Offline check that proton-run.sh puts the blit ring on with a lifted frame rate, and only then.

A lifted rate (VICTORY_FRAME_RATE) makes frames faster than one blit slot can show them (boat and prison showed fewer
frames than at 30, docs/learnings/present.md). The stub Wine here prints the VKB_BLIT_RING it was given."""

import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest

TOOLS = pathlib.Path(__file__).resolve().parent
WINE = '#!/bin/bash\necho "ring=${VKB_BLIT_RING-unset}"\n'
# Runs what stands behind "--", as gamescope does.
GAMESCOPE = '#!/bin/bash\nwhile [ "$1" != -- ]; do shift; done\nshift\nDISPLAY=:9 "$@"\n'


def values(*kinds):
    """The values of these kinds that the loader's own test reads too."""
    lines = [line.split() for line in (TOOLS / "frame-rate-values.txt").read_text().splitlines() if line[0] != "#"]
    return [value for kind, *of_kind in lines if kind in kinds for value in of_kind]


class Ring(unittest.TestCase):
    def start(self, display=":9", **switches):
        """proton-run.sh's lines (stdout and stderr) with these switches set."""
        temp = tempfile.mkdtemp(prefix="proton-run-ring-")
        self.addCleanup(shutil.rmtree, temp, True)
        root = pathlib.Path(temp)
        for path, text in (("tools/proton-run.sh", (TOOLS / "proton-run.sh").read_text()),
                           ("tools/lib.sh", (TOOLS / "lib.sh").read_text()),
                           ("proton/files/bin/wine", WINE), ("bin/gamescope", GAMESCOPE),
                           ("prefix/pfx/system.reg", ""),
                           ("vktory.conf", f"VKTORY_PROTON={root}/proton\nVKTORY_PREFIX={root}/prefix\n")):
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            (root / path).write_text(text)
            (root / path).chmod(0o755)
        env = {"PATH": f"{root}/bin:{os.environ['PATH']}", "HOME": temp, **switches}
        if display:
            env["DISPLAY"] = display
        run = subprocess.run([root / "tools/proton-run.sh", "victory.exe"], env=env, text=True, timeout=30,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.assertEqual(run.returncode, 0, run.stdout)
        return run.stdout.splitlines()

    def test_a_rate_the_title_keeps_changes_nothing(self):
        for rate in (None, "", *values("kept", "refused")):
            switches = {} if rate is None else {"VICTORY_FRAME_RATE": rate}
            for ring in (None, "0", "1"):
                given = {} if ring is None else {"VKB_BLIT_RING": ring}
                with self.subTest(rate=rate, ring=ring):
                    self.assertEqual(self.start(**switches, **given), [f"ring={ring or 'unset'}"])

    def test_a_lifted_rate_puts_the_ring_on_and_says_so_once(self):
        for rate in values("lifted", "diagnostics"):
            for display in (":9", None):
                with self.subTest(rate=rate, display=display):
                    line, ring = self.start(display, VICTORY_FRAME_RATE=rate)
                    self.assertEqual(ring, "ring=1")
                    self.assertIn(f"VICTORY_FRAME_RATE={rate}", line)
                    self.assertIn("VKB_BLIT_RING=1", line)

    def test_a_ring_set_by_hand_is_obeyed(self):
        self.assertEqual(self.start(VICTORY_FRAME_RATE="40", VKB_BLIT_RING="1"), ["ring=1"])
        line, ring = self.start(VICTORY_FRAME_RATE="40", VKB_BLIT_RING="0")
        self.assertEqual(ring, "ring=0")
        self.assertIn("WARN", line)
        self.assertIn("dropped", line)


if __name__ == "__main__":
    unittest.main()

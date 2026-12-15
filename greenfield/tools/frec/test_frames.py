#!/usr/bin/env python3
"""Unit tests of the summary lines frames.py prints, on small synthetic run folders: the frames with fresh shader work
stay out of the first line, and `every frame counted` has them.

    python3 -I greenfield/tools/frec/test_frames.py"""

import os
import re
import subprocess
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
OFF = 1000  # wall minus monotonic seconds of the synthetic runs


def make_run(root, frames):
    """A run folder whose frames, from world 0 on, are `frames`: (ms, the counters of its frec line)."""
    d = os.path.join(root, 'run'); os.makedirs(d)
    world = int(time.time()) - 7200  # whole second: the marker is HH:MM:SS
    t = (world - OFF) * 10**9 + 10**6
    lines = [f'{t - 5} period_ps 10000 0', f'{t} present 1 0']
    for n, (ms, counters) in enumerate(frames, 2):
        t += int(ms * 1e6)
        lines += [f'{t} present {n} 0', f'{t + 1000} frec {n} {counters} |']
    with open(os.path.join(d, 'lat.txt'), 'w') as f: f.write('\n'.join(lines) + '\n')
    os.utime(os.path.join(d, 'lat.txt'), ns=(t + 1000 + OFF * 10**9,) * 2)
    with open(os.path.join(d, 'autorun.txt'), 'w') as f:
        f.write('autorun: in the world at ' + time.strftime('%H:%M:%S', time.localtime(world)) + '\n')
    os.utime(os.path.join(d, 'autorun.txt'), (world + 1, world + 1))
    return d


class EveryFrame(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()

    def tearDown(self):
        self.tmp.cleanup()

    def run_tool(self, frames, *args):
        return subprocess.run([sys.executable, '-I', os.path.join(HERE, 'frames.py'), make_run(self.tmp.name, frames), '0', '60', '--no-perf', '-n', '0', *args],
                              capture_output=True, text=True)

    def report(self, frames, *args):
        r = self.run_tool(frames, *args)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout

    def line(self, out, start):
        found = [l for l in out.splitlines() if l.startswith(start)]
        self.assertEqual(len(found), 1, (start, out))
        return found[0]

    def test_every_number_of_the_line(self):
        # No two of the numbers are equal: fresh frames of 45, 120 and 36 ms (the last with two kinds of work, one
        # frame), and the longest of all made nothing.
        out = self.report([(20, 'pipe=0')] * 10 + [(30, 'pipe=0')] * 50 + [(34, 'pipe=0')] * 35 + [(60, 'pipe=0'), (150, 'pipe=0')]
                          + [(45, 'pipe=2'), (120, 'xl=1'), (36, 'pexl=1 pipe=1')])
        self.assertRegex(out, r'(?m)^97 frames, world 0\.\.\d+ s: mean 32\.0 ms .* p50 30\.0 p90 34\.0 p99 150\.0 max 150\.0; over 33\.3 ms: 37 frames \(38\.1 %\), 168 ms above the line$')
        self.assertEqual(self.line(out, 'every frame counted: '),
                         'every frame counted: 100 frames, mean 33.0 ms (30.29 fps), p50 30.0 p90 34.0 p99 150.0 max 150.0; over 33.3 ms: 40 frames '
                         '(40.0 %), 269 ms above the line; >= 50 ms: 3, >= 100 ms: 2; the frames with fresh shader work among them: 3, 201 ms of whole '
                         'frames, 3 over 33.3 ms, longest 120.0 ms')

    def test_the_percentiles_are_the_first_lines_rule_on_every_frame(self):
        out = self.report([(10 + i / 10, 'pipe=0') for i in range(200)] + [(50 + i, 'pipe=1') for i in range(50)])
        self.assertIn('p50 22.5 p90 75.0 p99 97.0 max 99.0;', self.line(out, 'every frame counted: '))

    def test_each_kind_of_shader_work_is_counted(self):
        out = self.report([(30, 'pipe=0 xl=0 pexl=0')] * 5 + [(30, 'pipe=1'), (30, 'xl=1'), (30, 'pexl=1')])
        self.assertIn('among them: 3, 90 ms of whole frames, 0 over 33.3 ms, longest 30.0 ms', self.line(out, 'every frame counted: '))

    def test_without_shader_work_both_counts_are_the_same(self):
        out = self.report([(30, 'pipe=0')] * 9 + [(70, 'pipe=0')])
        numbers = lambda l: re.search(r'mean .* ms above the line', l)[0]
        every = self.line(out, 'every frame counted: ')
        self.assertEqual(numbers(self.line(out, '10 frames, world ')), numbers(every))
        self.assertTrue(every.endswith('; >= 50 ms: 1, >= 100 ms: 0; the frames with fresh shader work among them: 0, 0 ms of whole frames, 0 over 33.3 ms'), every)

    def test_a_frame_on_a_limit(self):
        # Over a limit means longer than it; 50 and 100 ms count from there on.
        out = self.report([(30, 'pipe=0')] * 6 + [(35, 'pipe=0'), (35, 'pipe=1'), (50, 'pipe=1'), (100, 'pipe=0')], '-m', '35')
        every = self.line(out, 'every frame counted: ')
        self.assertIn('over 35 ms: 2 frames (20.0 %), 80 ms above the line; >= 50 ms: 2, >= 100 ms: 1;', every)
        self.assertTrue(every.endswith('among them: 2, 85 ms of whole frames, 1 over 35 ms, longest 50.0 ms'), every)

    def test_abba_still_reads_the_first_line(self):
        # orchestra/abba.py takes the first match of these two in the report: the line without the fresh frames.
        out = self.report([(34, 'pipe=0')] * 8 + [(40, 'pipe=0'), (90, 'pipe=1')], '-m', '35')
        self.assertEqual(re.search(r'over 35 ms: \d+ frames \(([\d.]+) %\)', out)[1], '11.1')
        self.assertEqual(re.search(r'\((?:[\d.]+) %\), (\d+) ms above the line', out)[1], '5')

    def test_a_frame_outside_the_window_is_in_neither_count(self):
        out = self.report([(1000, 'pipe=0')] * 59 + [(900, 'pipe=0'), (200, 'pipe=1')])
        self.assertIn('every frame counted: 60 frames', self.line(out, 'every frame counted: '))

    def test_a_window_of_fresh_frames_only_is_refused(self):
        r = self.run_tool([(30, 'pipe=1')] * 5)
        self.assertNotEqual(r.returncode, 0)
        self.assertNotIn('every frame counted', r.stdout)


if __name__ == '__main__':
    unittest.main()

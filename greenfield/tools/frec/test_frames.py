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

    def report(self, frames, *args):
        r = subprocess.run([sys.executable, '-I', os.path.join(HERE, 'frames.py'), make_run(self.tmp.name, frames), '0', '60', '--no-perf', '-n', '0', *args],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout

    def line(self, out, start):
        found = [l for l in out.splitlines() if l.startswith(start)]
        self.assertEqual(len(found), 1, (start, out))
        return found[0]

    def test_a_long_frame_that_made_a_pipeline_is_in_the_second_count_only(self):
        out = self.report([(30, 'pipe=0')] * 97 + [(60, 'pipe=0'), (1300, 'pipe=2'), (40, 'xl=1')])
        self.assertRegex(out, r'(?m)^98 frames, world 0\.\.\d+ s: mean 30\.3 ms .* p99 60\.0 max 60\.0; over 33\.3 ms: 1 frames \(1\.0 %\), 27 ms above the line$')
        every = self.line(out, 'every frame counted: ')
        self.assertIn('100 frames, mean 43.1 ms (23.20 fps), p50 30.0 p90 30.0 p99 1300.0 max 1300.0; over 33.3 ms: 3 frames (3.0 %), 1300 ms above the line', every)
        self.assertIn('>= 50 ms: 2, >= 100 ms: 1', every)
        self.assertIn('with shader or pipeline work: 2 frames, 1340 ms, 2 over 33.3 ms, longest 1300.0 ms', every)

    def test_each_kind_of_shader_work_is_counted(self):
        out = self.report([(30, 'pipe=0 xl=0 pexl=0')] * 5 + [(30, 'pipe=1'), (30, 'xl=1'), (30, 'pexl=1')])
        self.assertIn('with shader or pipeline work: 3 frames, 90 ms, 0 over 33.3 ms, longest 30.0 ms', self.line(out, 'every frame counted: '))

    def test_without_shader_work_both_counts_are_the_same(self):
        out = self.report([(30, 'pipe=0')] * 9 + [(70, 'pipe=0')])
        first = self.line(out, '10 frames, world ')
        every = self.line(out, 'every frame counted: ')
        numbers = lambda l: re.search(r'mean .* ms above the line', l)[0]
        self.assertEqual(numbers(first), numbers(every))
        self.assertIn('with shader or pipeline work: 0 frames, 0 ms, 0 over 33.3 ms', every)

    def test_the_limit_of_the_first_line_is_the_limit_of_the_second(self):
        out = self.report([(34, 'pipe=0')] * 9 + [(36, 'pipe=1')], '-m', '35')
        self.assertIn('over 35 ms: 1 frames (10.0 %), 1 ms above the line', self.line(out, 'every frame counted: '))
        # abba.py takes the first `over 35 ms` of the report: still the one without the fresh frames.
        self.assertEqual(re.search(r'over 35 ms: \d+ frames \(([\d.]+) %\)', out)[1], '0.0')


if __name__ == '__main__':
    unittest.main()

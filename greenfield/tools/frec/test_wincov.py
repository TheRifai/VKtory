#!/usr/bin/env python3
"""Unit tests of wincov.py (window coverage, the A/B span check) and of the coverage line frames.py prints, on small
synthetic run folders (lat.txt with present events, autorun.txt with the world marker).

    python3 -I greenfield/tools/frec/test_wincov.py"""

import contextlib
import io
import os
import subprocess
import sys
import tempfile
import time
import unittest

sys.dont_write_bytecode = True  # no __pycache__ next to the script
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import wincov  # noqa: E402

OFF = 1000  # wall minus monotonic seconds of the synthetic runs
FRAME = 1 / 30


def make_run(root, name, upto, start=-3.0, lost=(), freeze=None, marker=True, torn=False):
    """A run folder: presents every 1/30 s from world `start` to `upto` s, numbered from 1. `lost`: (from_s, to_s)
    whose presents are numbered but not written (rows lost); `freeze`: (at_s, s) a pause with no present and no
    number skipped; `torn`: a last line cut off."""
    d = os.path.join(root, name); os.makedirs(d)
    world_wall = int(time.time()) - 7200  # whole second: the marker is HH:MM:SS
    mono = lambda s: int((world_wall + s - OFF) * 1e9)
    lines = [f'{mono(start - 1)} period_ps 10000 0']
    s = start; n = 0; last = start
    while s < upto:
        n += 1
        if not (lost and lost[0] <= s < lost[1]):
            lines.append(f'{mono(s)} bstart 1 2')
            lines.append(f'{mono(s) + 1000} present {n} 0'); last = s
        s += FRAME
        if freeze and freeze[0] <= s < freeze[0] + FRAME: s += freeze[1]
    text = '\n'.join(lines) + '\n' + (f'{mono(last) + 5000} pres' if torn else '')
    with open(os.path.join(d, 'lat.txt'), 'w') as f: f.write(text)
    os.utime(os.path.join(d, 'lat.txt'), (world_wall + last, world_wall + last))
    if marker:
        with open(os.path.join(d, 'autorun.txt'), 'w') as f:
            f.write('autorun: in the world at ' + time.strftime('%H:%M:%S', time.localtime(world_wall)) + '\n')
        os.utime(os.path.join(d, 'autorun.txt'), (world_wall + 1, world_wall + 1))
    return d


def put_log(d, lat_newer_by, name='log.txt', parent=False):
    """A game log in run `d` (or its parent) whose mtime is `lat_newer_by` s before lat.txt's."""
    lat = os.stat(os.path.join(d, 'lat.txt')).st_mtime
    p = os.path.join(os.path.dirname(d) if parent else d, name)
    with open(p, 'w') as f: f.write('log\n')
    os.utime(p, (lat - lat_newer_by, lat - lat_newer_by))
    return p


class Coverage(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.root = self.tmp.name

    def tearDown(self):
        self.tmp.cleanup()

    def cov(self, d, a=0.0, b=150.0, gap=wincov.GAP_MS):
        return wincov.run_coverage(d, a, b, gap)

    def test_full_run_covers_the_window(self):
        c = self.cov(make_run(self.root, 'full', 152))
        self.assertTrue(c['marker'])
        self.assertAlmostEqual(c['start'], 0.0, places=6)
        self.assertGreater(c['end'], 149.9)
        self.assertGreater(c['pct'], 99.9)
        self.assertEqual((c['lost'], c['gaps'], c['bad']), (0, [], 0))
        self.assertIn('window coverage: 100.0 % of world 0..150 s (frames from 0.00 to 149.9', wincov.line(c))

    def test_run_that_stopped_early(self):
        c = self.cov(make_run(self.root, 'short', 30))
        self.assertLess(c['end'], 30.01)
        self.assertAlmostEqual(c['pct'], 20.0, delta=0.1)

    def test_lost_rows_are_counted_and_not_covered(self):
        c = self.cov(make_run(self.root, 'lost', 152, lost=(40.0, 42.0)))
        self.assertEqual(c['lost'], 60)
        self.assertEqual(len(c['gaps']), 1)
        t, ms, n = c['gaps'][0]
        self.assertAlmostEqual(ms, 2033, delta=40); self.assertEqual(n, 60); self.assertAlmostEqual(t, 39.97, delta=0.05)
        self.assertAlmostEqual(c['pct'], 100 * (150 - 2.03) / 150, delta=0.1)
        self.assertIn('presents lost in the trace: 60', wincov.line(c))
        self.assertIn('(60 presents lost)', wincov.line(c))

    def test_a_real_freeze_is_a_gap_but_covered(self):
        c = self.cov(make_run(self.root, 'freeze', 152, freeze=(60.0, 3.0)))
        self.assertEqual(c['lost'], 0)
        self.assertEqual(len(c['gaps']), 1); self.assertGreater(c['gaps'][0][1], 3000)
        self.assertGreater(c['pct'], 99.9)
        self.assertIn('gaps over 1000 ms: 1 (30', wincov.line(c))

    def test_gap_threshold(self):
        d = make_run(self.root, 'freeze', 152, freeze=(60.0, 3.0))
        self.assertEqual(self.cov(d, gap=5000)['gaps'], [])

    def test_cut_off_last_line_is_unreadable(self):
        c = self.cov(make_run(self.root, 'torn', 152, torn=True))
        self.assertEqual(c['bad'], 1)
        self.assertIn('unreadable lat lines: 1', wincov.line(c))

    def test_open_window_ends_at_the_last_present(self):
        c = wincov.run_coverage(make_run(self.root, 'open', 80), 0.0, None)
        self.assertTrue(c['open']); self.assertGreater(c['pct'], 99.9)
        self.assertIn("of world 0 s to the trace's end", wincov.line(c))

    def test_no_marker(self):
        c = self.cov(make_run(self.root, 'nomark', 152, marker=False))
        self.assertFalse(c['marker'])
        self.assertIn('NO world marker', wincov.line(c))

    def test_no_frames_in_the_window(self):
        c = self.cov(make_run(self.root, 'early', 20), a=30.0, b=60.0)
        self.assertIsNone(c['start']); self.assertEqual(c['pct'], 0.0)
        self.assertIn('window coverage: 0 %', wincov.line(c))


class LatTimeCheck(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.root = self.tmp.name

    def tearDown(self):
        self.tmp.cleanup()

    def test_no_log(self):
        d = make_run(self.root, 'r', 152)
        self.assertIsNone(wincov.lat_age(d))
        self.assertIn('no log to compare', wincov.time_line(None))
        self.assertFalse(wincov.lat_copied(None))

    def test_the_folder_the_run_wrote(self):
        d = make_run(self.root, 'r', 152)
        put_log(d, 0.5); put_log(d, -0.1, 'vk.log')   # the newest log counts: vk.log, 0.1 s after lat.txt
        x, name = wincov.lat_age(d)
        self.assertAlmostEqual(x, -0.1, delta=0.01); self.assertEqual(name, 'vk.log')
        self.assertEqual(wincov.time_line((x, name)), 'lat.txt time check: lat.txt is 0.1 s older than vk.log')
        self.assertFalse(wincov.lat_copied((x, name)))

    def test_a_later_copy(self):
        d = make_run(self.root, 'r', 152); put_log(d, 9.0)
        age = wincov.lat_age(d)
        self.assertAlmostEqual(age[0], 9.0, delta=0.01)
        self.assertEqual(wincov.time_line(age), 'lat.txt time check: lat.txt is 9.0 s newer than log.txt')
        self.assertTrue(wincov.lat_copied(age))

    def test_log_in_the_parent_folder(self):
        d = make_run(self.root, 'r', 152); put_log(d, 120.0, 'vk.log', parent=True)
        self.assertEqual(wincov.lat_age(d)[1], os.path.join('..', 'vk.log'))
        self.assertTrue(wincov.lat_copied(wincov.lat_age(d)))

    def test_slack(self):
        self.assertFalse(wincov.lat_copied((2.0, 'log.txt'))); self.assertTrue(wincov.lat_copied((2.1, 'log.txt')))


class SpanCheck(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.root = self.tmp.name

    def tearDown(self):
        self.tmp.cleanup()

    def main(self, *args):
        out = io.StringIO(); err = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = wincov.main([str(x) for x in args])
        return code, out.getvalue() + err.getvalue()

    def test_same_span_passes(self):
        a1 = make_run(self.root, 'a1', 152); b1 = make_run(self.root, 'b1', 151, start=-1.0)
        code, out = self.main(0, 150, a1, b1)
        self.assertEqual(code, 0, out); self.assertIn('OK: 2 runs cover the same span', out)

    def test_short_arm_is_refused(self):
        a1 = make_run(self.root, 'a1', 152); b1 = make_run(self.root, 'b1', 30)
        code, out = self.main(0, 150, a1, b1)
        self.assertEqual(code, 1, out)
        self.assertIn('REFUSED', out); self.assertIn('covered spans end 120.0 s apart', out); self.assertIn('under 99 %', out)

    def test_tolerance(self):
        a1 = make_run(self.root, 'a1', 152); b1 = make_run(self.root, 'b1', 148.5)
        self.assertEqual(self.main(0, 150, a1, b1, '--min-pct', 90)[0], 0)
        self.assertEqual(self.main(0, 150, a1, b1, '--min-pct', 90, '--tol', 1)[0], 1)

    def test_lost_rows_refused_unless_allowed(self):
        a1 = make_run(self.root, 'a1', 152); b1 = make_run(self.root, 'b1', 152, lost=(40.0, 40.5))
        code, out = self.main(0, 150, a1, b1)
        self.assertEqual(code, 1); self.assertIn('presents lost in the trace inside the window', out)
        self.assertEqual(self.main(0, 150, a1, b1, '--max-lost', 20)[0], 0)

    def test_no_marker_refused(self):
        a1 = make_run(self.root, 'a1', 152); b1 = make_run(self.root, 'b1', 152, marker=False)
        code, out = self.main(0, 150, a1, b1)
        self.assertEqual(code, 1); self.assertIn('no world marker', out)

    def test_late_copy_refused(self):
        a1 = make_run(self.root, 'a1', 152); put_log(a1, 0.3)
        b1 = make_run(self.root, 'b1', 152); put_log(b1, 14.0, 'vk.log')
        code, out = self.main(0, 150, a1, b1)
        self.assertEqual(code, 1, out)
        self.assertIn('lat.txt time check: lat.txt is 14.0 s newer than vk.log', out)
        self.assertIn('b1: lat.txt is 14.0 s newer than vk.log (more than 2 s): a later copy', out)
        self.assertNotIn('a1: lat.txt is', out)
        # A single run is checked too.
        self.assertEqual(self.main(0, 150, b1)[0], 1)
        self.assertEqual(self.main(0, 150, a1)[0], 0)

    def test_missing_run_folder(self):
        code, out = self.main(0, 150, os.path.join(self.root, 'nothing'))
        self.assertEqual(code, 2); self.assertIn('cannot read', out)


class FramesPrintsTheLine(unittest.TestCase):
    """frames.py (the production reader) prints the coverage line and keeps its first summary line."""

    def test_frames_py(self):
        with tempfile.TemporaryDirectory() as root:
            d = make_run(root, 'lost', 152, lost=(40.0, 42.0))
            r = subprocess.run([sys.executable, '-I', os.path.join(HERE, 'frames.py'), d, '0', '150', '--no-perf', '-n', '0'],
                               capture_output=True, text=True, timeout=120)
            self.assertEqual(r.returncode, 0, r.stderr)
            lines = r.stdout.splitlines()
            self.assertRegex(lines[0], r'^\d+ frames, world 0\.\.150 s: mean ')
            cov = [l for l in lines if l.startswith('window coverage: ')]
            self.assertEqual(len(cov), 1, r.stdout)
            self.assertIn('presents lost in the trace: 60', cov[0])
            self.assertEqual(cov[0], wincov.line(wincov.run_coverage(d, 0.0, 150.0)))
            self.assertEqual(lines[-1], wincov.time_line(None))
            self.assertNotIn('WARNING', r.stdout + r.stderr)

    def frames(self, d):
        r = subprocess.run([sys.executable, '-I', os.path.join(HERE, 'frames.py'), d, '0', '150', '--no-perf', '-n', '0'],
                           capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r

    def test_frames_py_warns_on_a_late_copy_and_still_measures(self):
        with tempfile.TemporaryDirectory() as root:
            d = make_run(root, 'copy', 152); put_log(d, 0.2)
            ok = self.frames(d)
            self.assertIn('lat.txt time check: lat.txt is 0.2 s newer than log.txt', ok.stdout.splitlines())
            self.assertNotIn('WARNING', ok.stdout + ok.stderr)
            put_log(d, 30.0)
            r = self.frames(d)
            lines = r.stdout.splitlines()
            self.assertEqual(lines[:-2], ok.stdout.splitlines()[:-1])   # the same output before the check and warning
            self.assertEqual(lines[-2], 'lat.txt time check: lat.txt is 30.0 s newer than log.txt')
            self.assertTrue(lines[-1].startswith('WARNING: lat.txt is 30.0 s newer than log.txt: it is a later copy'))
            self.assertIn('WARNING: lat.txt is 30.0 s newer', r.stderr)


if __name__ == '__main__':
    unittest.main()

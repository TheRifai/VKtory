#!/usr/bin/env python3
"""Tests for schedsamp.py's stop conditions: play.sh's EXIT line however much is written after it (the old reader saw
only the last 4 KB), a line cut between two reads, EXIT text inside a title line or cut at the 64-byte carry (not
the end), an EXIT line at byte 0 of log.txt, log.txt made only after the start, the parent gone with no EXIT (while
waiting and while sampling, started the way play.sh starts it, with the note in its output file), EXIT winning over
a parent that goes at the same moment (no note), the cap on the wait for the title, and a bad cap refused. A stand-
in title (a python process with the title name in its command line, the run's VICTORY_EXE marker and a thread named
vkback-live) is the only process whose /proc it samples. Run: python3 -I test_schedsamp.py (about 55 s). Not while a
timed GPU job runs (it scans /proc)."""
import os, shutil, subprocess, sys, tempfile, time, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SAMP = os.path.join(HERE, 'schedsamp.py')
TITLE = 'schedsamp-fake-title.exe'
FAKE = ("import threading, time\n"
        "def live():\n"
        "    open('/proc/thread-self/comm', 'w').write('vkback-live')\n"
        "    time.sleep(60)\n"
        "threading.Thread(target=live, daemon=True).start()\n"
        "time.sleep(60)\n")
NOISE = b'x' * 20000 + b'\n'     # far more than the old 4 KB tail
# play.sh's form (play branches): a brace group in the shell itself, the sampler started in the background
# (HANG_SCHED=1), its output to a file in the run folder (play.sh: <run>/schedsamp.txt)
PLAY_FORM = '{ export VICTORY_EXE="$1"; OUTF="$2"; shift 2; "$@" > "$OUTF" 2>&1 & }; echo $!; read _'


def alive(pid):
    try:
        with open(f'/proc/{pid}/stat', 'rb') as f:
            return b') Z ' not in f.read()
    except OSError:
        return False


class SchedSamp(unittest.TestCase):
    def setUp(self):
        self.procs = []
        self.d = os.path.realpath(tempfile.mkdtemp(prefix='schedsamp-test-'))
        self.addCleanup(shutil.rmtree, self.d, True)
        self.log = os.path.join(self.d, 'log.txt')
        self.out = os.path.join(self.d, 'schedsamp.txt')
        open(self.log, 'wb').close()
        self.env = dict(os.environ, VKTORY_TITLE_EXE=TITLE, VICTORY_EXE=os.path.join(self.d, 'victory.exe'))
        self.env.pop('SCHEDSAMP_FIND_S', None)

    def tearDown(self):
        for p in self.procs:
            if p.poll() is None:
                p.kill()
            p.wait()
            for s in (p.stdin, p.stdout, p.stderr):
                if s:
                    s.close()

    def append(self, data):
        with open(self.log, 'ab') as f:
            f.write(data)

    def start(self, **env):
        p = subprocess.Popen([sys.executable, '-I', SAMP, self.d], env=dict(self.env, **env),
                             stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.procs.append(p)
        return p

    def title(self):
        p = subprocess.Popen([sys.executable, '-I', '-c', FAKE, TITLE], env=self.env)
        self.procs.append(p)
        return p

    def ends_within(self, p, secs):
        try:
            p.wait(timeout=secs)
            return True
        except subprocess.TimeoutExpired:
            return False

    def wait_sampling(self):
        sched = os.path.join(self.d, 'sched.txt')
        for _ in range(100):
            if os.path.exists(sched): break
            time.sleep(0.1)
        self.assertTrue(os.path.exists(sched), 'the stand-in title was not found')
        return sched

    def play_parent(self):
        """A shell that starts schedsamp as play.sh does and lives until its stdin is closed; returns (shell, pid)."""
        sh = subprocess.Popen(['bash', '-c', PLAY_FORM, 'x', os.path.join(self.d, 'victory.exe'), self.out,
                               sys.executable, '-I', SAMP, self.d],
                              env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.procs.append(sh)
        pid = int(sh.stdout.readline())
        self.addCleanup(self.kill_if_alive, pid)      # not a child of this test: never leave it behind
        return sh, pid

    @staticmethod
    def kill_if_alive(pid):
        if alive(pid):
            try:
                os.kill(pid, 9)
            except ProcessLookupError:
                pass

    def note(self):
        with open(self.out, 'rb') as f:
            return f.read()

    def assert_gone_after_parent(self, sh, pid):
        sh.stdin.close(); sh.wait()
        t0 = time.monotonic()
        while alive(pid) and time.monotonic() - t0 < 5:
            time.sleep(0.1)
        still = alive(pid)
        if still:
            try:
                os.kill(pid, 9)
            except ProcessLookupError:
                pass
        self.assertFalse(still, 'it outlived its parent with no EXIT line')

    def test_exit_under_much_later_output_while_waiting(self):
        p = self.start(); time.sleep(1.5)
        self.append(b'title line\n\nEXIT 124\n' + NOISE)
        self.assertTrue(self.ends_within(p, 4), 'EXIT followed by 20 kB was not seen while waiting for the title')
        self.assertEqual(p.returncode, 0)
        self.assertEqual(p.stderr.read(), b'', 'a clean EXIT stop printed something')

    def test_exit_under_much_later_output_while_sampling(self):
        self.title(); p = self.start()
        sched = self.wait_sampling()
        time.sleep(0.5)
        self.append(b'\nEXIT 0\n' + NOISE)
        self.assertTrue(self.ends_within(p, 3), 'EXIT followed by 20 kB was not seen while sampling')
        self.assertEqual(p.returncode, 0)
        self.assertEqual(p.stderr.read(), b'', 'a clean EXIT stop printed something')
        with open(sched) as f:
            self.assertIn('C ', f.read())

    def test_line_cut_between_reads(self):
        p = self.start(); time.sleep(1.5)
        self.append(b'title line\n\nEXI'); time.sleep(2.5)
        self.assertIsNone(p.poll(), 'a half-written EXIT line ended it')
        self.append(b'T 0\n' + NOISE)
        self.assertTrue(self.ends_within(p, 4), 'an EXIT line written in two parts was not seen')

    def test_exit_text_inside_a_line_is_not_the_end(self):
        self.append(b'title: EXIT 0 requested by script\nEXIT 5 is not at a line start either: xEXIT 5\n')
        p = self.start()
        self.assertFalse(self.ends_within(p, 3), 'EXIT text inside a line ended it')

    def test_carry_cut_just_before_exit_text(self):
        # the 64-byte carry starts exactly at "EXIT 0\n" inside a long title line: not a line start
        p = self.start(); time.sleep(1.5)
        self.append(b'title: ' + b'a' * 100 + b'EXIT 0\n' + b'y' * 57); time.sleep(2.5)   # at least one read between
        self.append(b'more\n')
        self.assertFalse(self.ends_within(p, 2.5), 'EXIT text at the start of the carry ended it')

    def test_exit_line_continued_is_not_the_end(self):
        p = self.start(); time.sleep(1.5)
        self.append(b'x\nEXIT 0'); time.sleep(2.5)   # at least one read between
        self.append(b' requested by title\n')
        self.assertFalse(self.ends_within(p, 2.5), 'a line that only starts with "EXIT 0" ended it')
        self.append(b'\nEXIT 0\n')
        self.assertTrue(self.ends_within(p, 3), 'the real EXIT line after it was not seen')

    def test_exit_at_byte_0(self):
        # the carry starts as a line start, so an EXIT line as the file's first bytes counts
        with open(self.log, 'wb') as f:
            f.write(b'EXIT 3\n')
        p = self.start()
        self.assertTrue(self.ends_within(p, 3), 'an EXIT line at byte 0 of log.txt was not seen')
        self.assertEqual(p.returncode, 0)
        self.assertEqual(p.stderr.read(), b'')

    def test_log_made_after_start(self):
        os.unlink(self.log)
        p = self.start(); time.sleep(1.5)
        self.assertIsNone(p.poll(), 'a missing log.txt ended it')
        self.append(b'line\n\nEXIT 0\n')
        self.assertTrue(self.ends_within(p, 3), 'EXIT in a log.txt made after the start was not seen')

    def test_parent_gone_without_exit_while_waiting(self):
        sh, pid = self.play_parent()
        time.sleep(1.5)                       # at least one check while the parent lives
        self.assertTrue(alive(pid), 'it ended while its parent was alive (no EXIT)')
        self.assert_gone_after_parent(sh, pid)
        self.assertIn(b'parent gone without an EXIT line', self.note())

    def test_exit_wins_over_parent_gone_at_once(self):
        sh, pid = self.play_parent()
        time.sleep(1.5)
        self.assertTrue(alive(pid), 'it ended while its parent was alive (no EXIT)')
        self.append(b'line\n\nEXIT 0\n')
        self.assert_gone_after_parent(sh, pid)
        self.assertEqual(self.note(), b'', 'EXIT was written before the parent went, yet it noted a missing EXIT')

    def test_parent_gone_without_exit_while_sampling(self):
        self.title()
        sh, pid = self.play_parent()
        sched = self.wait_sampling()
        time.sleep(0.5)
        self.assertTrue(alive(pid), 'it ended while its parent was alive (no EXIT)')
        self.assert_gone_after_parent(sh, pid)
        with open(sched) as f:
            self.assertIn('C ', f.read(), 'sched.txt was not written out')
        self.assertIn(b'parent gone without an EXIT line', self.note())

    def test_find_cap(self):
        p = self.start(SCHEDSAMP_FIND_S='2')
        self.assertTrue(self.ends_within(p, 8), 'it kept waiting for a title past SCHEDSAMP_FIND_S')
        self.assertEqual(p.returncode, 1)
        self.assertIn(b'giving up', p.stderr.read())

    def test_bad_find_cap_refused(self):
        for bad in ('0', '-1', 'nan', 'inf', 'x'):
            p = self.start(SCHEDSAMP_FIND_S=bad)
            self.assertTrue(self.ends_within(p, 3), bad)
            self.assertNotEqual(p.returncode, 0, bad)
            self.assertIn(b'bad SCHEDSAMP_FIND_S', p.stderr.read(), bad)


if __name__ == '__main__':
    unittest.main()

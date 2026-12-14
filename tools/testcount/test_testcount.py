#!/usr/bin/env python3
"""Unit tests of testcount.py: cargo's output parsed per test binary, the floor check, the manifest, and `run`
with a stand-in command.

    python3 -I tools/testcount/test_testcount.py"""

import contextlib
import io
import os
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True  # no __pycache__ next to the script
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import testcount as tc  # noqa: E402

CARGO = """\
   Compiling vkback v0.1.0 (/x/greenfield/vkback)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 1m 02s
     Running unittests src/lib.rs (target/debug/deps/frame-eae2e237ce30f35b)

running 15 tests
test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s

     Running unittests src/lib.rs (target/debug/deps/vkback-19f331598c3faed8)

running 197 tests
test live::twinslots::twin_slot_reused_keeps_drawn_depth ... ignored, needs the GPU
no SM 6.6 device; skipped
test result: FAILED. 180 passed; 2 failed; 13 ignored; 0 measured; 0 filtered out; finished in 0.99s

     Running tests/policy.rs (target/debug/deps/policy-d7c93fdf202bd07f)
test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s
     Running unittests src/lib.rs (target/x86_64-pc-windows-msvc/debug/deps/victory_shader-c05ee041cde6bf97.exe)
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 241 filtered out; finished in 1.44s
   Doc-tests victory_core

running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
"""


def quiet(f, *a):
    out = io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
        r = f(*a)
    return r, out.getvalue()


class Parse(unittest.TestCase):
    def test_counts_per_binary(self):
        counts, skipped = tc.parse(CARGO.splitlines(True))
        self.assertEqual(counts['frame src/lib.rs'], [15, 0, 0, 0])
        self.assertEqual(counts['vkback src/lib.rs'], [180, 2, 13, 0])
        self.assertEqual(counts['policy tests/policy.rs'], [6, 0, 0, 0])
        self.assertEqual(counts['victory_shader src/lib.rs'], [3, 0, 0, 241])
        self.assertEqual(counts['victory_core doc-tests'], [0, 0, 0, 0])
        self.assertEqual(skipped, ['no SM 6.6 device; skipped'])

    def test_coloured_output(self):
        """CARGO_TERM_COLOR=always (ci.yml): cargo's status words and libtest's verdicts come wrapped in colour codes."""
        bold_green, bold_red, green, red, reset = '\x1b[1m\x1b[92m', '\x1b[1m\x1b[31m', '\x1b[32m', '\x1b[31m', '\x1b[0m'
        text = (CARGO
                .replace('     Running ', f'{bold_green}     Running{reset} ')
                .replace('   Doc-tests ', f'{bold_green}   Doc-tests{reset} ')
                .replace('test result: ok.', f'test result: {green}ok{reset}.')
                .replace('test result: FAILED.', f'test result: {red}FAILED{reset}.')
                .replace('no SM 6.6 device; skipped', f'{bold_red}no SM 6.6 device; skipped{reset}'))
        self.assertIn('\x1b[', text)
        self.assertEqual(tc.parse(text.splitlines(True)), tc.parse(CARGO.splitlines(True)))
        counts, _ = tc.parse(text.splitlines(True))
        self.assertNotIn('(unnamed binary)', counts)
        self.assertEqual(counts['vkback src/lib.rs'], [180, 2, 13, 0])
        self.assertEqual(counts['victory_core doc-tests'], [0, 0, 0, 0])

    def test_result_without_a_header(self):
        counts, _ = tc.parse(['test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n'])
        self.assertEqual(counts, {'(unnamed binary)': [2, 0, 0, 0]})


class Check(unittest.TestCase):
    def run_check(self, spec, text=CARGO):
        counts, skipped = tc.parse(text.splitlines(True))
        lines = []
        return tc.check('s', spec, counts, skipped, lines.append), '\n'.join(lines)

    def test_floors_met(self):
        bad, out = self.run_check({'floor': {'frame src/lib.rs': 15, 'vkback src/lib.rs': 182}})
        self.assertEqual(bad, [], out)
        self.assertIn('testcount: ok, suite s', out)
        self.assertIn('no floor: add "policy tests/policy.rs" = 6', out)
        self.assertNotIn('doc-tests', out)   # binaries that ran nothing and have no floor stay quiet

    def test_failed_tests_count_as_ran(self):
        self.assertEqual(self.run_check({'floor': {'vkback src/lib.rs': 182}})[0], [])

    def test_fewer_than_the_floor(self):
        bad, out = self.run_check({'floor': {'vkback src/lib.rs': 184}})
        self.assertEqual(bad, ['vkback src/lib.rs: 182 ran, floor 184'])
        self.assertIn('FEWER THAN THE FLOOR', out); self.assertIn('testcount: FAILED', out)

    def test_binary_that_did_not_run(self):
        bad, out = self.run_check({'floor': {'umem src/lib.rs': 22}})
        self.assertEqual(bad, ['umem src/lib.rs: did not run (floor 22)'])
        self.assertIn('DID NOT RUN', out)

    def test_filtered_out_does_not_count(self):
        bad, _ = self.run_check({'floor': {'victory_shader src/lib.rs': 4}})
        self.assertEqual(bad, ['victory_shader src/lib.rs: 3 ran, floor 4'])

    def test_raise_hint(self):
        self.assertIn('floor can be raised to 15', self.run_check({'floor': {'frame src/lib.rs': 10}})[1])

    def test_skipped_lines(self):
        self.assertEqual(len(self.run_check({'max_skipped': 0})[0]), 1)
        self.assertEqual(self.run_check({'max_skipped': 1})[0], [])
        self.assertEqual(self.run_check({})[0], [])   # no limit set: not checked


class Manifest(unittest.TestCase):
    def test_the_repository_manifest(self):
        m = tc.load()
        for s in ('root', 'gpu-lib', 'loader-windows', 'greenfield', 'policy', 'x11', 'vkback-gpu', 'vkback-twinslots'):
            self.assertIn(s, m)
        for s, spec in m.items():
            self.assertTrue(spec['cmd'].strip(), s)
            self.assertTrue(os.path.isdir(os.path.join(tc.ROOT, spec.get('dir', '.'))), s)
            self.assertTrue(spec.get('floor'), f'{s}: no floors')
            for k, v in spec['floor'].items():
                self.assertRegex(k, r'^\S+ (src/\S+|tests/\S+|doc-tests)$', s)
                self.assertIsInstance(v, int); self.assertGreater(v, 0, f'{s}: {k}')

    def test_ci_workflow_runs_every_ci_suite(self):
        """ci.yml runs its tests through testcount.py, so the floors are checked where the tests run."""
        with open(os.path.join(tc.ROOT, '.github', 'workflows', 'ci.yml')) as f: ci = f.read()
        for s in ('root', 'gpu-lib', 'greenfield', 'policy', 'x11'):
            self.assertIn(f'tools/testcount/testcount.py run {s}\n', ci)


class Main(unittest.TestCase):
    """main() on a manifest whose suite command is a stand-in for cargo: it prints CARGO and exits with a status."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); t = self.tmp.name
        self.log = os.path.join(t, 'cargo.txt')
        with open(self.log, 'w') as f: f.write(CARGO)
        self.fake_cargo = os.path.join(t, 'fake_cargo.py')
        with open(self.fake_cargo, 'w') as f:
            f.write('import sys\nsys.stdout.write(open(sys.argv[1]).read())\nsys.exit(int(sys.argv[2]))\n')
        self.old = tc.MANIFEST; tc.MANIFEST = os.path.join(t, 'counts.toml')

    def tearDown(self):
        tc.MANIFEST = self.old; self.tmp.cleanup()

    def fake(self, floor, code=0):
        with open(tc.MANIFEST, 'w') as f:
            f.write(f'[fake]\ndir = "."\ncmd = "{sys.executable} -I {self.fake_cargo} {self.log} {code}"\n'
                    f'[fake.floor]\n"frame src/lib.rs" = 15\n"vkback src/lib.rs" = {floor}\n')

    def test_run_passes(self):
        self.fake(182)
        out_log = os.path.join(self.tmp.name, 'out.txt')
        code, out = quiet(tc.main, ['run', 'fake', '--log', out_log])
        self.assertEqual(code, 0, out)
        with open(out_log) as f: self.assertEqual(f.read(), CARGO)

    def test_run_fails_on_a_missed_floor(self):
        self.fake(190)
        code, out = quiet(tc.main, ['run', 'fake'])
        self.assertEqual(code, 1, out); self.assertIn('vkback src/lib.rs: 182 ran, floor 190', out)

    def test_run_passes_the_commands_failure_on(self):
        self.fake(182, code=101)
        code, out = quiet(tc.main, ['run', 'fake'])
        self.assertEqual(code, 101, out); self.assertIn('the command failed (exit 101)', out)

    def test_check_and_count(self):
        self.fake(190)
        self.assertEqual(quiet(tc.main, ['check', 'fake', self.log])[0], 1)
        code, out = quiet(tc.main, ['count', self.log])
        self.assertEqual(code, 0); self.assertIn('"vkback src/lib.rs" = 182  # 180 passed, 2 failed', out)

    def test_usage(self):
        self.fake(1)
        self.assertEqual(quiet(tc.main, [])[0], 2)
        self.assertEqual(quiet(tc.main, ['run', 'nope'])[0], 2)
        code, out = quiet(tc.main, ['run', 'fake', '--log'])
        self.assertEqual(code, 2); self.assertIn('--log needs a file', out)


if __name__ == '__main__':
    unittest.main()

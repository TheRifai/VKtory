#!/usr/bin/env python3
"""testcount.py: run a test suite and fail when fewer tests ran than its floor (tools/testcount/counts.toml).

    python3 -I tools/testcount/testcount.py run <suite> [--log FILE]   run the suite's command, then check
    python3 -I tools/testcount/testcount.py check <suite> <log>...     check saved output of the suite's command
    python3 -I tools/testcount/testcount.py count <log>...             tests run per test binary, as floor lines
    python3 -I tools/testcount/testcount.py list                       the suites and their commands

Why: a test that stops running passes silently. A cfg left on a test module, a renamed test that a gate's filter no
longer matches, a test binary that is not built, or GPU tests that compile out on this platform all leave cargo's
summary green with fewer tests in it (victory-shader's on-card tests are cfg(windows): `cargo test -p victory-shader`
on Linux does not run them, and nothing said so).

A suite's floors count the tests that RAN (passed + failed; not ignored or filtered out) per test binary, keyed
`<binary> <source>` as cargo names them: "Running unittests src/lib.rs (target/debug/deps/vkback-<hash>)" is
`vkback src/lib.rs`, "Running tests/policy.rs (.../policy-<hash>)" is `policy tests/policy.rs`, "Doc-tests umem"
is `umem doc-tests`. A binary with a floor that ran fewer, or did not run at all, fails the check. A binary without
a floor is reported, not failed. `max_skipped`: the most output lines saying "skipped" (tests that return early
without their device print it; the suite's command needs --nocapture so the lines are shown).

Exit: 0 every floor met; 1 a floor missed (or too many skips); the command's own exit status when it failed; 2 usage.
A floor is lowered only on purpose, in the commit that removes the tests, with the reason."""
import os
import re
import shlex
import subprocess
import sys
import tomllib

HERE = os.path.dirname(os.path.realpath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
MANIFEST = os.path.join(HERE, 'counts.toml')

RUNNING = re.compile(r'^\s*Running (?:unittests )?(\S+) \((.+)\)\s*$')
DOCTESTS = re.compile(r'^\s*Doc-tests (\S+)\s*$')
RESULT = re.compile(r'test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out')
SKIPPED = re.compile(r'\bskipped\b')
# Terminal colour and style codes. With CARGO_TERM_COLOR=always (ci.yml sets it) cargo starts its "Running" and
# "Doc-tests" lines with them and colours "ok"/"FAILED" in "test result"; the patterns above match none of those.
ANSI = re.compile(r'\x1b\[[0-9;]*[A-Za-z]')


def binary_key(src, path):
    """`<binary> <source>` of a cargo "Running" line: the file name of `path` without the build hash and .exe."""
    stem = os.path.basename(path.replace('\\', '/'))
    if stem.lower().endswith('.exe'): stem = stem[:-4]
    stem = re.sub(r'-[0-9a-f]{8,}$', '', stem)
    return f'{stem} {src}'


def parse(lines):
    """Counts per test binary {key: [passed, failed, ignored, filtered]} and the lines that say "skipped", from the
    output of cargo test (stdout and stderr together, in order). Colour codes are removed from each line first."""
    counts = {}; skipped = []; key = None
    for l in lines:
        l = ANSI.sub('', l)
        m = RUNNING.match(l)
        if m: key = binary_key(m[1], m[2]); continue
        m = DOCTESTS.match(l)
        if m: key = f'{m[1]} doc-tests'; continue
        m = RESULT.search(l)
        if m:
            k = key or '(unnamed binary)'
            c = counts.setdefault(k, [0, 0, 0, 0])
            for i, g in enumerate((1, 2, 3, 5)): c[i] += int(m[g])
            key = None; continue
        if SKIPPED.search(l): skipped.append(l.rstrip('\n'))
    return counts, skipped


def load():
    with open(MANIFEST, 'rb') as f:
        return tomllib.load(f)


def check(suite, spec, counts, skipped, out=print):
    """Prints the table and the verdict; returns the problems [str] (empty: every floor met)."""
    floors = spec.get('floor', {})
    bad = []
    out(f'testcount: suite {suite}: tests that ran (passed + failed) per test binary against the floor in tools/testcount/counts.toml')
    for k in sorted(set(floors) | set(counts)):
        p, f, ig, fo = counts.get(k, (0, 0, 0, 0)); ran = p + f
        if k not in floors:
            if ran == 0: continue   # e.g. a crate's doc-tests when it has none
            out(f'  {k:40s} {ran:5d} ran ({p} passed, {f} failed, {ig} ignored)  no floor: add "{k}" = {ran}')
            continue
        fl = floors[k]
        if k not in counts:
            verdict = 'DID NOT RUN'; bad.append(f'{k}: did not run (floor {fl})')
        elif ran < fl:
            verdict = 'FEWER THAN THE FLOOR'; bad.append(f'{k}: {ran} ran, floor {fl}')
        else:
            verdict = 'ok' + (f' (floor can be raised to {ran})' if ran > fl else '')
        out(f'  {k:40s} {ran:5d} ran ({p} passed, {f} failed, {ig} ignored, {fo} filtered out)  floor {fl:5d}  {verdict}')
    ms = spec.get('max_skipped')
    if ms is not None:
        out(f'  lines saying "skipped": {len(skipped)} (allowed {ms})')
        for l in skipped[:10]: out(f'    {l.strip()[:160]}')
        if len(skipped) > ms: bad.append(f'{len(skipped)} lines say "skipped" (allowed {ms}): tests returned early without their device')
    if bad:
        out(f'testcount: FAILED, suite {suite} ran fewer tests than expected:')
        for b in bad: out(f'  - {b}')
        out('  A test was removed, renamed out of the filter, compiled out (cfg), or its binary did not run. If the drop is '
            'intended, lower the floor in tools/testcount/counts.toml in the same commit and say why.')
    else:
        out(f'testcount: ok, suite {suite}: every floor met')
    return bad


def run(suite, spec, log=None):
    """Runs the suite's command from its folder, output passed through (and to `log`); returns the exit status."""
    cmd = shlex.split(spec['cmd'])
    cwd = os.path.join(ROOT, spec.get('dir', '.'))
    env = dict(os.environ, **{k: v.replace('{root}', ROOT) for k, v in spec.get('env', {}).items()})
    print(f'testcount: suite {suite}: {spec["cmd"]} (in {spec.get("dir", ".")})', flush=True)
    lines = []
    lf = open(log, 'w') if log else None
    try:
        with subprocess.Popen(cmd, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                              errors='replace') as pr:
            for l in pr.stdout:
                sys.stdout.write(l); lines.append(l)
                if lf: lf.write(l)
        sys.stdout.flush()
    finally:
        if lf: lf.close()
    counts, skipped = parse(lines)
    bad = check(suite, spec, counts, skipped)
    if pr.returncode != 0:
        print(f'testcount: the command failed (exit {pr.returncode})')
        return pr.returncode
    return 1 if bad else 0


def main(argv):
    if not argv or argv[0] not in ('run', 'check', 'count', 'list'):
        print(__doc__.split('\n\n')[0] + '\n' + __doc__.split('\n\n')[1], file=sys.stderr); return 2
    m = load()
    if argv[0] == 'list':
        for s, spec in m.items():
            print(f'{s:18s} in {spec.get("dir", "."):12s} {spec["cmd"]}  ({len(spec.get("floor", {}))} floors)')
        return 0
    if argv[0] == 'count':
        if len(argv) < 2: print('testcount.py count <log>...', file=sys.stderr); return 2
        lines = []
        for p in argv[1:]:
            with open(p, errors='replace') as f: lines += f.readlines()
        counts, skipped = parse(lines)
        for k, (p, f, ig, fo) in sorted(counts.items()):
            print(f'"{k}" = {p + f}  # {p} passed, {f} failed, {ig} ignored, {fo} filtered out')
        if skipped: print(f'# {len(skipped)} lines say "skipped"')
        return 0
    if len(argv) < 2 or argv[1] not in m:
        print(f'testcount.py: unknown suite {argv[1] if len(argv) > 1 else "(none)"}; suites: {", ".join(m)}', file=sys.stderr)
        return 2
    suite, spec = argv[1], m[argv[1]]
    if argv[0] == 'check':
        if len(argv) < 3: print('testcount.py check <suite> <log>...', file=sys.stderr); return 2
        lines = []
        for p in argv[2:]:
            with open(p, errors='replace') as f: lines += f.readlines()
        counts, skipped = parse(lines)
        return 1 if check(suite, spec, counts, skipped) else 0
    log = None
    if '--log' in argv:
        i = argv.index('--log') + 1
        if i >= len(argv): print('testcount.py run <suite> --log FILE: --log needs a file', file=sys.stderr); return 2
        log = argv[i]
    return run(suite, spec, log)


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))

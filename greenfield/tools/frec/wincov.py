#!/usr/bin/env python3
"""wincov.py <from_s> <to_s> <run-dir> <run-dir>... [--tol S] [--gap-ms MS] [--max-lost N] [--min-pct P]:
how much of a world window each run's latency trace covers, and the check that the runs of an A/B comparison cover
the same span. Exit 0: the runs compare; 1: refused (the reasons are printed); 2: a run cannot be read.

Why: a 0..150 s window that held frames only for world 0..30 s (the game stopped early) still printed a mean, p99 and
fps, and nothing said the arms measured different stretches of the game. Compare runs only after this check passes.

A run's coverage of the window [from, to) in world seconds (world 0 = 'in the world at' of autorun.txt or
autopress.txt, as frames.py; without that marker world 0 is the trace's first event and the run does not compare):
  - covered span: from the start of the first frame that ends in the window (not before `from`) to the last present
    in the window; for an open window (frames.py without from/to) the window ends at that last present;
  - presents lost: the trace numbers presents 1, 2, 3... (vkback live.rs `lat::ev("present", n)`); a number missing
    between two frames in the window is a present whose rows did not reach the trace; their gaps are not covered;
  - gaps: frames in the window longer than --gap-ms (default 1000): a freeze the run really had, or lost rows when
    presents are missing inside it;
  - unreadable lines: lines of lat.txt cut off (the game was killed while the trace was written) or without a
    leading timestamp and kind (counted; wincov.py skips them).
coverage % = (covered span - gaps with lost presents) / window length.
lat.txt time check: world 0 is anchored on lat.txt's file time, so lat.txt must not be newer than the run's newest
log.txt / vk.log (in the run folder or its parent) by more than 2 s; a later copy shifts the window by the difference,
and a shift under ~35 s still shows 100 % coverage (the trace starts 32-47 s before world entry).

The refusal (one run or several): their covered spans start or end more than --tol seconds apart (default 2: the world
marker has 1 s steps), a run covers under --min-pct of the window (default 99), lost more than --max-lost presents
in it (default 0), has no world marker, or its lat.txt is more than 2 s newer than its logs. frames.py prints the
same two lines for its own window (a WARNING instead of the refusal)."""
import os
import re
import sys
import time

GAP_MS = 1000.0
LAT_SLACK = 2.0   # s lat.txt may be newer than the run's newest log (the trace writer flushes within ~1 s)


def world_ns(d):
    """World entry of run `d` on the lat trace's clock (ns, CLOCK_MONOTONIC), None without a marker. The marker is a
    wall-clock time of day; the offset wall minus monotonic is the run's (a reboot since resets the monotonic
    clock): lat.txt's last event time against the file's mtime (the writer flushes within ~a second). A lat.txt
    copied or touched later (a newer mtime) moves world 0 by as much: its coverage line then shows frames starting
    late in the window (a copy made 2 min after the run: frames from world 74 s)."""
    p_ = os.path.join(d, 'lat.txt'); last = None
    with open(p_, 'rb') as f:
        f.seek(0, 2); f.seek(max(0, f.tell() - 65536))
        for l in f.read().split(b'\n'):
            q = l.split(None, 1)
            if q and q[0].isdigit(): last = int(q[0])
    off_w = os.stat(p_).st_mtime - last / 1e9 if last else time.time() - time.clock_gettime(time.CLOCK_MONOTONIC)
    for log in ('autorun.txt', 'autopress.txt'):
        path = os.path.join(d, log)
        if not os.path.isfile(path):
            continue
        mt = os.stat(path).st_mtime
        t = time.localtime(mt)
        with open(path) as marker:
            for line in marker:
                m = re.search(r'in the world at (\d+):(\d+):(\d+)', line)
                if m:
                    w_ = time.mktime((t.tm_year, t.tm_mon, t.tm_mday, int(m[1]), int(m[2]), int(m[3]), 0, 0, -1))
                    if w_ > mt + 60: w_ -= 86400  # the run crossed midnight
                    return (w_ - off_w) * 1e9
    return None


def unreadable(l, p):
    """True for a lat.txt line `l` (`p`: its whitespace split) that carries no whole event: cut off (no line end:
    the game was killed while the trace was written), no leading timestamp, or no kind."""
    return not l.endswith('\n') or len(p) < 2 or not p[0].isdigit()


def read_presents(d):
    """(present events [(t_ns, n)] in trace order, first event time, unreadable lines) of run `d`'s lat.txt."""
    pres = []; bad = 0; first = None
    with open(os.path.join(d, 'lat.txt'), errors='replace') as f:
        for l in f:
            p = l.split(None, 3)
            if unreadable(l, p): bad += 1; continue
            if first is None: first = int(p[0])
            if len(p) == 4 and p[1] == 'present' and p[2].isdigit() and p[3].strip().isdigit():
                pres.append((int(p[0]), int(p[2])))
    pres.sort(key=lambda e: e[0])
    return pres, first, bad


def coverage(pres, world, a, b, gap_ms=GAP_MS, bad=0, marker=True):
    """Coverage of the world window [a, b) seconds (b None: open, ends at the last present in it) by the present
    events `pres` [(t_ns, n)] sorted by time, world 0 at `world` ns. A frame counts when it ends in the window, as
    in frames.py."""
    w = lambda t: (t - world) / 1e9
    idx = [i for i, (t, _) in enumerate(pres) if a <= w(t) and (b is None or w(t) < b)]
    c = dict(a=a, b=b, open=b is None, frames=len(idx), bad=bad, marker=marker, lost=0, disorder=0, gaps=[],
             start=None, end=None, pct=0.0)
    if not idx:
        return c
    i0 = idx[0]
    c['start'] = max(a, w(pres[i0 - 1][0])) if i0 > 0 else w(pres[i0][0])
    c['end'] = w(pres[idx[-1]][0])
    lost_s = 0.0
    for i in idx:
        if i == 0: continue
        (t0, n0), (t1, n1) = pres[i - 1], pres[i]
        miss = n1 - n0 - 1
        if miss < 0: c['disorder'] += 1
        elif miss > 0:
            c['lost'] += miss
            lost_s += min(w(t1), c['end']) - max(w(t0), c['start'])
        ms = (t1 - t0) / 1e6
        if ms > gap_ms: c['gaps'].append((w(t0), ms, max(miss, 0)))
    length = (b if b is not None else c['end']) - a
    c['pct'] = 100.0 * max(0.0, c['end'] - c['start'] - lost_s) / length if length > 0 else 100.0
    return c


def line(c, gap_ms=GAP_MS):
    """The one-line summary (frames.py prints it after its summary block)."""
    win = f"{c['a']:g} s to the trace's end" if c['open'] else f"{c['a']:g}..{c['b']:g} s"
    if c['start'] is None:
        s = f'window coverage: 0 % of world {win} (no frames in the window)'
    else:
        s = f"window coverage: {c['pct']:.1f} % of world {win} (frames from {c['start']:.2f} to {c['end']:.2f} s)"
    g = c['gaps']
    gs = ', '.join(f'{ms:.0f} ms at {t:.1f} s' + (f' ({n} presents lost)' if n else '')
                   for t, ms, n in sorted(g, key=lambda z: -z[1])[:3])
    s += f"; gaps over {gap_ms:g} ms: {len(g)}" + (f' ({gs}{", ..." if len(g) > 3 else ""})' if g else '')
    s += f"; presents lost in the trace: {c['lost']}"
    if c['disorder']: s += f", out of order: {c['disorder']}"
    s += f"; unreadable lat lines: {c['bad']}"
    if not c['marker']: s += '; NO world marker (world 0 = the first event)'
    return s


def lat_age(d):
    """(seconds lat.txt's mtime is after the newest of log.txt / vk.log in run `d` or its parent, that log's name),
    None without such a log. world_ns anchors world 0 on lat.txt's mtime; the game writes its logs until it exits,
    so a lat.txt much newer than them is a copy, and its world window is shifted by the difference. Coverage alone
    does not show shifts under ~35 s: the trace starts 32-47 s before world entry, so a shifted window is still full."""
    lat = os.stat(os.path.join(d, 'lat.txt')).st_mtime
    logs = []
    for folder in (d, os.path.dirname(os.path.abspath(d))):
        for name in ('log.txt', 'vk.log'):
            p_ = os.path.join(folder, name)
            if os.path.isfile(p_): logs.append((os.stat(p_).st_mtime, os.path.relpath(p_, d)))
    if not logs:
        return None
    mt, name = max(logs)
    return lat - mt, name


def time_line(age):
    """The lat.txt time check line (`age`: lat_age's result)."""
    if age is None:
        return 'lat.txt time check: no log to compare (no log.txt or vk.log in the run folder or its parent)'
    x, name = age
    return f'lat.txt time check: lat.txt is {x:.1f} s newer than {name}' if x >= 0 else \
        f'lat.txt time check: lat.txt is {-x:.1f} s older than {name}'


def lat_copied(age):
    """True when lat.txt is more than LAT_SLACK s newer than the run's newest log: a later copy, window shifted."""
    return age is not None and age[0] > LAT_SLACK


def run_coverage(d, a, b, gap_ms=GAP_MS):
    world = world_ns(d)
    pres, first, bad = read_presents(d)
    if first is None:
        raise ValueError(f'{d}: no events in lat.txt')
    c = coverage(pres, world if world is not None else first, a, b, gap_ms, bad, world is not None)
    c['latage'] = lat_age(d)
    return c


def compare(covs, tol=2.0, min_pct=99.0, max_lost=0):
    """Reasons [str] the runs {name: coverage} do not compare; empty when they do."""
    why = []
    for n, c in covs.items():
        if lat_copied(c.get('latage')):
            why.append(f"{n}: lat.txt is {c['latage'][0]:.1f} s newer than {c['latage'][1]} (more than {LAT_SLACK:g} s): "
                       f"a later copy, its world window is shifted by about that much; measure in the folder the run wrote")
        if not c['marker']: why.append(f'{n}: no world marker in autorun.txt/autopress.txt, its world seconds are not the others\'')
        if c['start'] is None: why.append(f'{n}: no frames in the window'); continue
        if c['pct'] < min_pct: why.append(f"{n}: covers {c['pct']:.1f} % of the window, under {min_pct:g} %")
        if c['lost'] > max_lost: why.append(f"{n}: {c['lost']} presents lost in the trace inside the window (allowed {max_lost})")
    ok = {n: c for n, c in covs.items() if c['start'] is not None}
    for k, what in (('start', 'start'), ('end', 'end')):
        if len(ok) > 1:
            lo = min(ok, key=lambda n: ok[n][k]); hi = max(ok, key=lambda n: ok[n][k])
            if ok[hi][k] - ok[lo][k] > tol:
                why.append(f'covered spans {what} {ok[hi][k] - ok[lo][k]:.1f} s apart ({lo} {ok[lo][k]:.1f} s, '
                           f'{hi} {ok[hi][k]:.1f} s), more than {tol:g} s')
    return why


def main(argv):
    opt = dict(tol=2.0, gap=GAP_MS, lost=0, pct=99.0)
    flags = {'--tol': ('tol', float), '--gap-ms': ('gap', float), '--max-lost': ('lost', int), '--min-pct': ('pct', float)}
    a = list(argv)
    for f, (k, conv) in flags.items():
        if f in a:
            i = a.index(f); opt[k] = conv(a[i + 1]); del a[i:i + 2]
    if len(a) < 3:
        print(__doc__.split('\n\n')[0], file=sys.stderr); return 2
    lo, hi, runs = float(a[0]), float(a[1]), a[2:]
    covs = {}
    for d in runs:
        try:
            covs[d] = run_coverage(d, lo, hi, opt['gap'])
        except (OSError, ValueError) as e:
            print(f'wincov.py: cannot read {d}: {e}', file=sys.stderr); return 2
        print(f'{d}: {line(covs[d], opt["gap"])}')
        print(f'{d}: {time_line(covs[d]["latage"])}')
    why = compare(covs, opt['tol'], opt['pct'], opt['lost'])
    if why:
        print('REFUSED: these runs do not measure the same stretch of the game, so their numbers do not compare:')
        for w_ in why: print('  - ' + w_)
        return 1
    print(f'OK: {len(covs)} runs cover the same span of world {lo:g}..{hi:g} s (within {opt["tol"]:g} s)')
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))

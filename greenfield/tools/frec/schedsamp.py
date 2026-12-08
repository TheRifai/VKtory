#!/usr/bin/env python3
"""schedsamp.py <run-dir> [period_ms=20]: per-thread on-CPU and run-queue wait of the title process at frame
resolution, for the frame flight recorder (vkback frec.rs, frames.py). Reads /proc/<pid>/task/<tid>/schedstat
(ns on CPU, ns waiting for a CPU, slices) through file descriptors kept open, so a sample is one pread per thread;
the task list and names are read again every 0.5 s. Its own process, never touches the game's threads (rule 31).
Writes <run-dir>/sched.txt:
  C <tid> <comm>                                         (a thread seen, or renamed)
  S <clock_monotonic_ns> <tid>:<cpu_us>:<wait_us> ...    (threads that ran or waited since the last sample)
Off-CPU time of a thread in a sample = period - cpu - wait (sleeping, blocked on a lock, IO, a fault).
Waits for the title process (VKTORY_TITLE_EXE) with VICTORY_EXE of this run and a vkback-live thread (as
<scratch>/vram3/tsamp.py, which samples ticks and faults every 0.5 s). Ends when the run's log.txt has play.sh's
"\nEXIT <rc>\n" line (read from a kept offset, so any amount written after it cannot hide it), when its parent
(play.sh) is gone, or, still waiting for the title, after SCHEDSAMP_FIND_S seconds (default 900). Without these an
orphan would scan /proc every second and disturb later runs."""
import glob, math, os, re, sys, time

D = os.path.realpath(sys.argv[1]); P = (float(sys.argv[2]) if len(sys.argv) > 2 else 20.0) / 1000
exe = os.path.join(D, 'victory.exe')
TITLE = os.path.basename(os.environ['VKTORY_TITLE_EXE']).encode()  # tools/vktory.conf
try:
    FIND_S = float(os.environ.get('SCHEDSAMP_FIND_S', '900'))
except ValueError:
    FIND_S = float('nan')
if not (math.isfinite(FIND_S) and FIND_S > 0):
    sys.exit(f"schedsamp: bad SCHEDSAMP_FIND_S={os.environ.get('SCHEDSAMP_FIND_S')!r} (want a finite number > 0)")
EXIT_LINE = re.compile(rb'\nEXIT [0-9]+\n')   # play.sh writes it as printf '\nEXIT %s\n': a line of its own
PPID = os.getppid()
_log = {'off': 0, 'carry': b'\n', 'exit': False}   # the carry starts as a line start


def ended():
    """EXIT seen in log.txt (read on from the last offset; the carry joins a line cut between reads), or else the
    parent gone (this process re-parented, or started already orphaned): then a note on stderr, since the run ended
    without its EXIT line."""
    if not _log['exit']:
        try:
            # play.sh only appends to log.txt after its one truncate at the start, so the kept offset never passes the end
            with open(os.path.join(D, 'log.txt'), 'rb') as f:
                f.seek(_log['off']); chunk = f.read(); _log['off'] = f.tell()
            buf = _log['carry'] + chunk
            _log['exit'] = EXIT_LINE.search(buf) is not None
            _log['carry'] = buf[-64:]
        except OSError:
            pass
    if _log['exit']:
        return True
    if os.getppid() != PPID or PPID == 1:
        print('schedsamp: parent gone without an EXIT line; stopping', file=sys.stderr, flush=True)
        return True
    return False


def find():
    for p in glob.glob('/proc/[0-9]*'):
        try:
            if TITLE not in open(p + '/cmdline', 'rb').read(): continue
            if ('VICTORY_EXE=' + exe).encode() not in open(p + '/environ', 'rb').read().split(b'\0'): continue
            for t in glob.glob(p + '/task/*/comm'):
                if open(t).read().strip() == 'vkback-live': return p
        except OSError:
            pass
    return None


pid = None
t_find = time.monotonic()
while pid is None:
    if ended(): sys.exit(0)
    if time.monotonic() - t_find > FIND_S:
        print(f'schedsamp: no title after {FIND_S:.0f} s; giving up', file=sys.stderr); sys.exit(1)
    pid = find()
    if pid is None: time.sleep(1)
out = open(os.path.join(D, 'sched.txt'), 'w', buffering=1 << 20)
fds = {}; last = {}; comms = {}; next_scan = 0.0
try:
    while True:
        now = time.monotonic()
        if now >= next_scan:
            next_scan = now + 0.5
            if ended(): break
            try: tids = os.listdir(pid + '/task')
            except OSError: break
            alive = set(tids)
            for t in list(fds):
                if t not in alive:
                    os.close(fds.pop(t)); last.pop(t, None)
            for t in tids:
                try:
                    c = open(f'{pid}/task/{t}/comm').read().strip()
                    if comms.get(t) != c:
                        comms[t] = c; out.write(f'C {t} {c}\n')
                    if t not in fds: fds[t] = os.open(f'{pid}/task/{t}/schedstat', os.O_RDONLY)
                except OSError:
                    pass
        ns = time.clock_gettime_ns(time.CLOCK_MONOTONIC)
        parts = []
        for t, fd in list(fds.items()):
            try: v = os.pread(fd, 80, 0).split()
            except OSError:
                os.close(fd); del fds[t]; continue
            if len(v) < 2: continue
            c, w = int(v[0]), int(v[1]); o = last.get(t)
            last[t] = (c, w)
            if o and (c != o[0] or w != o[1]):
                parts.append(f'{t}:{(c - o[0]) // 1000}:{(w - o[1]) // 1000}')
        if parts: out.write(f'S {ns} ' + ' '.join(parts) + '\n')
        time.sleep(max(0.0, P - (time.monotonic() - now)))
finally:
    out.close()

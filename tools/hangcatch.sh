#!/usr/bin/env bash
# hangcatch.sh <run dir>: the load-hang catcher, started by play.sh beside autopress when HANG_CATCH=1 (default off).
# Read-only towards the title: it reads /proc and the run's logs, and (unless HANG_CATCH_WINEDBG=0) asks Proton's
# winedbg for every thread's backtrace. Ruling: reviews/fable-gate1-point2-20261205.md, "Catcher spec".
#
# It arms once 3 "victory_gpu::host" lines (one a second while the title draws) are in log.txt. It fires once, when
# no new host line has come for HANG_CATCH_SECS (default 12) s while log.txt still grows (the title's HLE threads
# still log) and log.txt has no EXIT line. On firing it writes <run>/hang/:
#   when.txt       the time and why it fired; "HANG" as its last line once the dump is complete
#   proc-1.txt, proc-2.txt  per thread of the title process and the wineserver: tid, comm, stat, State, context
#                  switches, wchan; taken 2 s apart (CPU time that moved = spinning, none = sleeping)
#   lat-tail.txt   the last 200 lines of VKB_LAT's file;  vk-tail.txt  the last 100 lines of vk.log
#   winedbg-procs.txt, winedbg-bt.txt  winedbg's process list, then attach, info thread, bt all, detach
# Then it ends the run (wineserver -k), so a hung load does not use the rest of RUN_WAIT_SECS.
# HANG_CATCH_TEST=N: fire at world + N s on a healthy run (tests the dump; the run is NOT ended, so the test also
# shows whether the title goes on after winedbg detaches). HANG_CATCH_WINEDBG=0: skip the winedbg step.
# A texcheck event (WORLD_AT "texcheck") stalls the renderer for a minute or more by design, so the catcher disarms
# for the rest of the run once autopress.txt shows one (task 41b: it fired 12 s after each boat texcheck).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
D=$(realpath -- "${1:?run dir}")
L=$D/log.txt H=$D/hang
SECS=${HANG_CATCH_SECS:-12} TEST=${HANG_CATCH_TEST:-}
WINE=$VKTORY_PROTON/files/bin/wine
export WINEPREFIX=$VKTORY_PREFIX/pfx WINEFSYNC=1 WINEDEBUG=-all

ended() { grep -aq 'EXIT [0-9]' "$L" 2>/dev/null; }
# Reads only what log.txt gained since the last look (a timed run's log grows to ~6 MB): sets NEW (host lines in
# it) and GONE (1 when it holds the EXIT line).
off=0
look() {
    local size chunk
    size=$(stat -c %s "$L" 2>/dev/null || echo 0) NEW=0 GONE=0
    [ "$size" -gt "$off" ] || return 0
    chunk=$(tail -c +$((off + 1)) "$L" 2>/dev/null | head -c $((size - off)))
    off=$size
    NEW=$(grep -ac 'victory_gpu::host' <<< "$chunk") || true
    grep -aq 'EXIT [0-9]' <<< "$chunk" && GONE=1
    return 0
}
# The title process of this run: the title exe on its command line and this run's vk.log in its environment.
title_pids() {
    local p
    for p in /proc/[0-9]*; do
        tr '\0' '\n' < "$p/cmdline" 2>/dev/null | grep -qF "$VKTORY_TITLE_EXE" || continue
        tr '\0' '\n' < "$p/environ" 2>/dev/null | grep -qxF "VKB_LIVE_LOG=$D/vk.log" || continue
        echo "${p#/proc/}"
    done
}
threads() {
    local p t
    for p in $(title_pids) $(pgrep -x wineserver); do
        echo "## pid $p: $(tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null | cut -c1-200)"
        for t in /proc/"$p"/task/*; do
            printf '%s %s | stat %s | %s | vol %s nonvol %s | wchan %s\n' "${t##*/}" \
                "$(cat "$t/comm" 2>/dev/null)" "$(cut -d' ' -f3,14,15,39 "$t/stat" 2>/dev/null)" \
                "$(grep -m1 '^State:' "$t/status" 2>/dev/null)" \
                "$(awk '/^voluntary_ctxt/{print $2}' "$t/status" 2>/dev/null)" \
                "$(awk '/^nonvoluntary_ctxt/{print $2}' "$t/status" 2>/dev/null)" "$(cat "$t/wchan" 2>/dev/null)"
        done
    done
}

dump() {
    mkdir -p "$H"
    echo "$(date '+%F %T') $1" > "$H/when.txt"
    echo "hangcatch: firing at $(date +%T): $1"
    threads > "$H/proc-1.txt" 2>&1
    sleep 2
    threads > "$H/proc-2.txt" 2>&1
    [ -n "${VKB_LAT:-}" ] && tail -n 200 "$VKB_LAT" > "$H/lat-tail.txt" 2>&1
    tail -n 100 "$D/vk.log" > "$H/vk-tail.txt" 2>&1
    if [ "${HANG_CATCH_WINEDBG:-1}" != 0 ]; then
        timeout 20 "$WINE" winedbg --command "info proc" > "$H/winedbg-procs.txt" 2>&1
        local w
        # winedbg lists the title under its launcher, 'victory.exe' (task 41b), not the title exe's own name.
        w=$(grep -aiE "'(victory\.exe|$(basename -- "$VKTORY_TITLE_EXE" | sed 's/[.]/\\./g'))'" "$H/winedbg-procs.txt" |
            grep -aoE '[0-9a-fA-F]{8}' | head -1)
        if [ -n "$w" ]; then
            printf 'attach 0x%s\ninfo thread\nbt all\ndetach\nquit\n' "$w" | timeout 45 "$WINE" winedbg > "$H/winedbg-bt.txt" 2>&1
            echo "winedbg rc $? (title 0x$w)" >> "$H/when.txt"
        else
            echo "winedbg: the title is not in winedbg's process list" >> "$H/when.txt"
        fi
    fi
    echo HANG >> "$H/when.txt"
}

armed=0 last=0 tlast=$(date +%s) tworld=
while :; do
    sleep 1
    look
    [ "$GONE" = 1 ] && break
    # play.sh started this catcher and waits for the run: once it is gone the run is over, EXIT line seen or not.
    kill -0 "$PPID" 2>/dev/null || { echo "hangcatch: play.sh gone at $(date +%T), no hang seen ($last host lines)"; exit 0; }
    now=$(date +%s) n=$((last + ${NEW:-0}))
    [ "$n" -gt "$last" ] && { last=$n; tlast=$now; }
    [ "$armed" = 0 ] && [ "$n" -ge 3 ] && { armed=1; echo "hangcatch: armed at $(date +%T) ($n host lines)"; }
    if [ -n "$TEST" ]; then
        [ -z "$tworld" ] && grep -aq 'in the world at' "$D/autopress.txt" 2>/dev/null && tworld=$now
        if [ -n "$tworld" ] && [ "$now" -ge $((tworld + TEST)) ]; then
            dump "TEST (HANG_CATCH_TEST=$TEST): world + $TEST s on a healthy run; the run goes on"
            exit 0
        fi
        continue
    fi
    [ "$armed" = 1 ] || continue
    if grep -aq 'texcheck at' "$D/autopress.txt" 2>/dev/null; then
        echo "hangcatch: disarmed at $(date +%T): a texcheck was asked (it stalls the renderer by design)"
        armed=2
    fi
    [ "$armed" = 1 ] || continue
    [ $((now - tlast)) -ge "$SECS" ] || continue
    # log.txt must still grow (the title's other threads log): a run that ended quietly is not a hang.
    [ $((now - $(stat -c %Y "$L" 2>/dev/null || echo 0))) -le 5 ] || continue
    ended && break
    dump "no host line for $((now - tlast)) s after $last host lines, log.txt still growing"
    echo "hangcatch: ending the run (wineserver -k)"
    "$VKTORY_PROTON/files/bin/wineserver" -k || true
    exit 0
done
echo "hangcatch: run ended at $(date +%T), no hang seen ($last host lines)"

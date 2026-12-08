#!/usr/bin/env bash
# play.sh [bin dir]: runs the title on vkback with the standard switch set, for playing or a manual check.
# Each start gets a fresh run folder under VKTORY_RUNS with log.txt (the PE side) and vk.log (vkback).
#
# Env:
#   RUN_SECS=N      end the run after N seconds (default: no limit, quit the title to end)
#   AUTOPRESS=0     do not press Enter (pad A) at start-up; by default it is pressed every 2 s until the
#                   world shows (>= 1000 draws a frame three samples in a row), then you drive
#   STORE_WARM=0    skip the shader store's warm step (tools/store-warm.sh)
#   VKTORY_SAVE=<name>  start from a saved copy of the title's saves (tools/save.sh restore <name>),
#                   then put the previous saves back when the run ends
#   VKTORY_CONSOLE=series-s   run the title's Series S version (default: series-x); the console the title
#                   sees is also written to <run>/console.txt
#   MEASURE=1       with VKTORY_LOCK=1: also hold the build lock for the whole run (measurement runs)
#   EXTRA_ENV="A=1 B=2"  more switches (each VKB_*/UMEM_*/VICTORY_* switch is documented where it is read;
#                   the list is greenfield/tools/policy/toggles.txt)
#   WORLD_AT="18:burst:60;40:key:L 0.5;70:key:J 0.5;90:shot"  timed input counted from the moment the
#                   world shows (needs AUTOPRESS=1), events split by ';', each N:kind[:arg] with N in seconds:
#                   N:key:<line> adds <line> to keys.txt, N:burst:<frames> shoots the next <frames> frames
#                   (<run>/shot-K.ppm, K counts on over the run), N:shot is N:burst:1, N:texcheck checks the
#                   textures filled from title memory against title memory (vk.log 'texcheck' lines; it stalls
#                   the renderer for a minute or more, and HANG_CATCH disarms on it). Each event and its
#                   shot numbers are logged in <run>/autopress.txt. Events at the same second run in the
#                   order given; times must not go back (bad lists exit 2 before the run). Leave a burst time to finish
#                   (frames divided by the run's frame rate: about 25 fps normally, about 10 fps under validation).
#                   A shot while another is open is skipped with a warning.
#   HANG_CATCH=1    start tools/hangcatch.sh beside autopress: on a load hang (no host line for 12 s while the
#                   title still logs) it saves thread states, log tails and a winedbg backtrace to <run>/hang/ and
#                   ends the run (see that file; HANG_CATCH_TEST=N, HANG_CATCH_WINEDBG=0); its lines: <run>/hangcatch.txt
#   HANG_SCHED=1    also sample the title's threads with schedsamp.py (<run>/sched.txt)
# F9 in the game window marks a moment: a "vkback mark N" line in vk.log and the frame as <run>/shot-markN.png.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

# WORLD_AT_FUNCTIONS_BEGIN
WORLD_AT_SLEEP_PID=
sleep_world_at() {
    sleep "$1" &
    WORLD_AT_SLEEP_PID=$!
    wait "$WORLD_AT_SLEEP_PID"
    local rc=$?
    WORLD_AT_SLEEP_PID=
    return "$rc"
}

stop_world_at_timer() {
    [ -n "${WORLD_AT_SLEEP_PID:-}" ] || return 0
    kill "$WORLD_AT_SLEEP_PID" 2>/dev/null || true
    wait "$WORLD_AT_SLEEP_PID" 2>/dev/null || true
    WORLD_AT_SLEEP_PID=
}

world_at() {
    local mode=${1:-run} ev n rest kind arg has_arg n_value last=-1 frames
    local t0 left shots=0 event_count=0
    local -a events
    case $mode in check|run) ;; *) echo "world_at: internal mode '$mode'" >&2; return 2 ;; esac
    if [ "$mode" = run ]; then
        world_at check || return $?
    fi
    [ -n "${WORLD_AT:-}" ] || return 0
    if [ "${AUTOPRESS:-1}" != 1 ]; then
        echo "world_at: WORLD_AT requires AUTOPRESS=1" >&2
        return 2
    fi
    [ "$mode" = check ] || t0=$(date +%s)
    IFS=';' read -ra events <<< "$WORLD_AT"
    for ev in "${events[@]}"; do
        ev=${ev#"${ev%%[![:space:]]*}"}
        ev=${ev%"${ev##*[![:space:]]}"}
        [ -n "$ev" ] || continue
        event_count=$((event_count + 1))
        if [[ $ev != *:* ]]; then
            echo "world_at: bad event '$ev' (want N:kind[:arg])" >&2
            return 2
        fi
        n=${ev%%:*}
        rest=${ev#*:}
        arg=
        has_arg=0
        if [[ $rest == *:* ]]; then
            kind=${rest%%:*}
            arg=${rest#*:}
            has_arg=1
        else
            kind=$rest
        fi
        if [[ ! $n =~ ^[0-9]+$ ]]; then
            echo "world_at: bad time in '$ev' (want non-negative integer seconds)" >&2
            return 2
        fi
        n_value=$((10#$n))
        if (( n_value < last )); then
            echo "world_at: time went back at '$ev'; events at the same second run in the order given" >&2
            return 2
        fi
        last=$n_value
        if [ "$mode" = run ]; then
            left=$((t0 + n_value - $(date +%s)))
            [ "$left" -lt -1 ] && echo "world_at: '$ev' runs $((-left)) s late (events run in the order given)"
            [ "$left" -gt 0 ] && sleep_world_at "$left"
            grep -aq 'EXIT [0-9]' "$D/log.txt" 2>/dev/null && { echo "world_at: the run ended before +$n s"; return 0; }
        fi
        case $kind in
            key)
                if [ -z "$arg" ]; then
                    echo "world_at: '$ev' needs a non-empty key line" >&2
                    return 2
                fi
                if [ "$mode" = run ]; then
                    printf '%s\n' "$arg" >> "$D/keys.txt"
                    echo "world_at: +$n s key '$arg' at $(date +%T)"
                fi
                ;;
            burst|shot)
                if [ "$kind" = shot ]; then
                    if (( has_arg )); then
                        echo "world_at: '$ev' does not take an argument" >&2
                        return 2
                    fi
                    frames=1
                else
                    if [[ ! $arg =~ ^[0-9]+$ ]]; then
                        echo "world_at: '$ev' needs a positive frame count" >&2
                        return 2
                    fi
                    frames=$((10#$arg))
                    if (( frames == 0 )); then
                        echo "world_at: '$ev' needs a positive frame count" >&2
                        return 2
                    fi
                fi
                if [ "$mode" = run ]; then
                    if [ -e "$D/shot.req" ]; then
                        echo "world_at: WARNING a shot request is still open; '$ev' was skipped"
                        continue
                    fi
                    # Write whole, then rename: vkback reads a .req it finds empty as one frame.
                    printf '%s\n' "$frames" > "$D/shot.req.tmp" && mv -f "$D/shot.req.tmp" "$D/shot.req"
                    echo "world_at: +$n s burst of $frames at $(date +%T): shot-$((shots + 1))..shot-$((shots + frames)).ppm if every frame came (vk.log 'vkback shot K' lines say)"
                    shots=$((shots + frames))
                fi
                ;;
            texcheck)
                if (( has_arg )); then
                    echo "world_at: '$ev' does not take an argument" >&2
                    return 2
                fi
                if [ "$mode" = run ]; then
                    # vkback's trigger thread sees <shot base>.texcheck within 20 ms and compares the textures
                    # filled from title memory against title memory at that present (vkback/src/texcheck.rs).
                    : > "$D/shot.texcheck"
                    echo "world_at: +$n s texcheck at $(date +%T) (vk.log 'texcheck' lines say what it found)"
                fi
                ;;
            *)
                echo "world_at: unknown kind in '$ev' (want key, burst, shot or texcheck)" >&2
                return 2
                ;;
        esac
    done
    if (( event_count == 0 )); then
        echo "world_at: WORLD_AT contains no events" >&2
        return 2
    fi
}

# WORLD_AT_FUNCTIONS_END

world_at check
B=$(realpath -m "${1:-$VKTORY_BIN}")
need "$B/victory.exe" "victory.exe (tools/build.sh)"
need "$B/libvkback_unix.so" "libvkback_unix.so (tools/build.sh)"
need "$B/translate-dir" "translate-dir (tools/build.sh)"
need "$B/rect-gs" "rect-gs (tools/build.sh)"
need "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" "the title executable (VKTORY_GAME_DIR, VKTORY_TITLE_EXE)"

# The console model the title sees, passed to `victory.exe run --console` (`apps/victory/src/main.rs`,
# `Console`). Checked before anything starts: a typo must not run the other version.
VKTORY_CONSOLE=${VKTORY_CONSOLE:-series-x}
case "$VKTORY_CONSOLE" in
    series-x|series-s) ;;
    *) echo "VKTORY_CONSOLE=$VKTORY_CONSOLE (want series-x or series-s)" >&2; exit 2 ;;
esac
export VKTORY_CONSOLE

mkdir -p -- "$VKTORY_RUNS"
# Concurrent launches must never share logs, input commands, or a save backup name.
D=$(mktemp -d -- "$VKTORY_RUNS/$(date +%Y%m%d-%H%M%S)-XXXXXX")
printf '%s\n' "$VKTORY_CONSOLE" > "$D/console.txt"
cat "$B/commit.txt" > "$D/build.txt" 2>/dev/null || true

"$(dirname "$0")/store-warm.sh" "$B" > "$D/store-warm.txt" 2>&1 || echo "store warm failed (see $D/store-warm.txt); the run translates on its own"

# The switches a run needs. Paths must be absolute: the title runs with another working directory.
export VICTORY_UMEM_SO=$B/libvkback_unix.so
export VKB_TRANSLATE_DIR=$B/translate-dir
export VKB_DXIL_PROBE=${VKB_DXIL_PROBE:-$VKTORY_DATA/vkback/dxil-probe}
export VICTORY_SHADER_LOOP_LIMIT=${VICTORY_SHADER_LOOP_LIMIT:-4096}
export VKB_LIVE_DIR=$D/vk VKB_LIVE_LOG=$D/vk.log VKB_LIVE_SHOT=$D/shot
export VICTORY_KEYS_FILE="Z:${D//\//\\}\\keys.txt"
: > "$D/keys.txt"
# shellcheck disable=SC2086
[ -n "${EXTRA_ENV:-}" ] && export $EXTRA_ENV
need "$VKB_DXIL_PROBE" "dxil-probe (tools/build-dxil-probe.sh)"

autopress() {
    local L=$D/log.txt K=$D/keys.txt
    trap 'stop_world_at_timer; exit 0' TERM
    sleep_world_at 5
    until grep -aq 'EXIT [0-9]' "$L" 2>/dev/null; do
        echo Enter >> "$K"
        if [ "$(sed 's/\x1b\[[0-9;]*m//g' "$L" 2>/dev/null | grep -aoE ' [0-9]+ draws/frame' | tail -3 | awk '$1>=1000' | wc -l)" -ge 3 ]; then
            echo "autopress: in the world at $(date +%T)"
            world_at
            return 0
        fi
        sleep_world_at 2
    done
}

# running <pid>: the process exists and is not a zombie (kill -0 is true for a zombie until it is reaped).
running() {
    local st
    st=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
    [[ $st != *") Z "* ]]
}

# end_output: after a signal, whoever read play.sh's output (a terminal now closed, a caller's pipe) may be gone with
# it: a write there would kill this shell (SIGPIPE) or fail. Say once where the rest goes, then write to the run folder.
end_output() {
    trap '' PIPE
    echo "play.sh: SIG$1 at $(date +%T); the rest of the end: $D/play-end.txt" >&2 || true
    exec >> "$D/play-end.txt" 2>&1
    echo "SIG$1 at $(date +%T)"
}

# end_title <pid>: end the title after a signal. wineserver -k at once and again at 5 s (a signal as the title starts
# finds no wineserver yet); at 20 s TERM to <pid> (with RUN_SECS it is timeout(1), which passes TERM to the title's
# whole process group); at 25 s KILL to <pid>'s process group if it leads one (timeout does), else to <pid>.
end_title() {
    local gp=$1 i
    echo "ending the title: wineserver -k"
    WINEPREFIX=$VKTORY_PREFIX/pfx "$VKTORY_PROTON/files/bin/wineserver" -k || true
    for ((i = 1; i <= 250; i++)); do
        sleep 0.1
        if ! running "$gp"; then
            echo "the title ended $((i / 10)).$((i % 10)) s after the first wineserver -k"
            return 0
        fi
        case $i in
            50) echo "still running at 5 s: wineserver -k again"
                WINEPREFIX=$VKTORY_PREFIX/pfx "$VKTORY_PROTON/files/bin/wineserver" -k || true ;;
            200) echo "still running at 20 s: TERM to its launcher (PID $gp)"
                 kill -TERM "$gp" 2>/dev/null ;;
        esac
    done
    echo "still running at 25 s: KILL to its launcher's group (PID $gp)"
    kill -KILL -- "-$gp" 2>/dev/null || kill -KILL "$gp" 2>/dev/null
}

run() {
    local autopress_pid= catch_pid= sched_pid= rc=0 gp got p i
    # Append mode: gamescope children that outlive the title share log.txt's descriptor; with a plain '>' their last
    # writes land at the old offset, on top of the EXIT line below. Truncated once here, then every writer appends,
    # so a late write lands after EXIT. EXIT is then not always the last line: readers grep for it.
    : > "$D/log.txt"
    # A signal during the save steps (run_with_save's traps) starts no title.
    if [ -n "$sig" ]; then
        got=$sig
        end_output "$got"
        rc=$((128 + $(kill -l "$got")))
        echo "SIG$got before the title started; not starting it"
        printf '\nEXIT %s\n' "$rc" >> "$D/log.txt"
        return "$rc"
    fi
    if [ "${AUTOPRESS:-1}" = 1 ]; then
        autopress > "$D/autopress.txt" 2>&1 &
        autopress_pid=$!
    fi
    [ "${HANG_CATCH:-0}" = 1 ] && { "$VKTORY_ROOT/tools/hangcatch.sh" "$D" > "$D/hangcatch.txt" 2>&1 & catch_pid=$!; }
    # schedsamp.py finds this run's title by VICTORY_EXE=<run>/victory.exe in its environment (a marker only).
    [ "${HANG_SCHED:-0}" = 1 ] && { export VICTORY_EXE=$D/victory.exe; python3 -I "$VKTORY_ROOT/greenfield/tools/frec/schedsamp.py" "$D" > "$D/schedsamp.txt" 2>&1 & sched_pid=$!; }
    # The title runs in the background and this shell waits for it, so a TERM, HUP or INT (gamescope closing on
    # Alt+F4, the terminal closed, Ctrl-C, the queue stopping) is handled here at once: the title is ended through its
    # prefix's wineserver and the end below still runs (EXIT line, wineserver -k; run_with_save's save restore).
    # Before 2026-12-08 such a signal killed this shell while it waited: no EXIT line, and Wine processes
    # (winedevice.exe) left running after every Alt+F4 owner session.
    if [ -n "${RUN_SECS:-}" ] && [ "$RUN_SECS" != 0 ]; then
        timeout "$RUN_SECS" "$VKTORY_ROOT/tools/proton-run.sh" "$B/victory.exe" run "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" --execute --console "$VKTORY_CONSOLE" >> "$D/log.txt" 2>&1 <&0 &
    else
        "$VKTORY_ROOT/tools/proton-run.sh" "$B/victory.exe" run "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" --execute --console "$VKTORY_CONSOLE" >> "$D/log.txt" 2>&1 <&0 &
    fi
    gp=$!
    while running "$gp" && [ -z "$sig" ]; do
        wait "$gp"                      # returns early when a trapped signal comes
    done
    got=$sig                            # how the run ended: a signal after this point changes nothing
    if [ -n "$got" ]; then
        end_output "$got"
        end_title "$gp"
    fi
    wait "$gp"; rc=$?
    [ -n "$got" ] && rc=$((128 + $(kill -l "$got")))
    # On a line of its own: a killed run leaves the last log line cut. A run ended by a signal says 128+N.
    printf '\nEXIT %s\n' "$rc" >> "$D/log.txt"
    # The helpers end by themselves on the EXIT line (hangcatch and schedsamp within about 1 s; schedsamp writes
    # sched.txt as it ends, so it gets up to 5 s before TERM). Stopped before the last wineserver -k, so a hang dump
    # still in progress cannot start a wineserver again during the save restore.
    for ((i = 0; i < 50; i++)); do
        running "${catch_pid:-0}" || running "${sched_pid:-0}" || break
        sleep 0.1
    done
    for p in $autopress_pid $catch_pid $sched_pid; do
        kill "$p" 2>/dev/null || true
        wait "$p" 2>/dev/null || true
    done
    WINEPREFIX=$VKTORY_PREFIX/pfx "$VKTORY_PROTON/files/bin/wineserver" -k || true
    return "$rc"
}

# The backup, title run and restore share one GPU lock. run_with_save runs as its own `bash -c` (below), so the
# restore trap stays inside that lock, ends with that shell, and the backup is retained if a restore fails. The signal
# traps come first: a TERM, HUP or INT (passed on by the top level and lock.sh, or sent to the group) waits for a
# save.sh step that runs, then ends the run cleanly, restore included; two save steps never run at once.
run_with_save() {
    sig=
    trap 'sig=${sig:-TERM}' TERM
    trap 'sig=${sig:-HUP}' HUP
    trap 'sig=${sig:-INT}' INT
    if [ -n "${VKTORY_SAVE:-}" ]; then
        before=before-run-$(basename "$D")-$$
        "$VKTORY_ROOT/tools/save.sh" backup "$before" || exit $?
        trap '"$VKTORY_ROOT/tools/save.sh" restore "$before" || exit 1; rm -rf "${VKTORY_DATA:?}/saves-backup/$before" || exit 1' EXIT
        "$VKTORY_ROOT/tools/save.sh" restore "$VKTORY_SAVE" || exit $?
    fi
    run
}

echo "run folder $D (build $(cat "$B/commit.txt" 2>/dev/null || echo '?'))"
rc=0
export -f run autopress world_at sleep_world_at stop_world_at_timer
export -f run_with_save
export -f running end_output end_title
# The run goes in a fresh shell (under the lock or not). Keep the resolved
# launcher path and options even when they came from the sourced config.
export B D VKTORY_ROOT VKTORY_SAVE RUN_SECS AUTOPRESS WORLD_AT
# This shell waits for the run in the background: a TERM, HUP or INT that reaches only this shell (gamescope ends its
# own child) is passed on as TERM (lock.sh passes it to the run shell; the shells started in the background ignore
# INT, so Ctrl-C ends a run as TERM, 143), and this shell waits for the run's own end, so loud-summary runs and the
# caller gets control back only once the title is gone and the save is back. play.sh then exits 128+N itself.
inner= got=
trap 'got=1; [ -z "$inner" ] || kill -TERM "$inner" 2>/dev/null || true' TERM HUP INT
if [ "${VKTORY_LOCK:-0}" = 1 ]; then
    "$VKTORY_ROOT/tools/lock.sh" gpu play bash -c run_with_save <&0 &    # <&0: keep stdin, as before
else
    bash -c run_with_save <&0 &
fi
inner=$!
[ -z "$got" ] || kill -TERM "$inner" 2>/dev/null || true     # a signal before inner was known
while running "$inner"; do wait "$inner" || true; done     # set -e: an interrupted wait is not an error
wait "$inner" || rc=$?
inner=
# Loud errors (AGENTS.md rule 9) and their owners go in <run>/loud.txt.
# LOUD_ISSUES=1 also checks open project issues on git.disroot.org.
if [ -n "$got" ]; then                  # this shell's reader may be gone with the signal
    trap '' PIPE
    python3 -I "$VKTORY_ROOT/greenfield/tools/loud/loud-summary.py" "$D" ${LOUD_ISSUES:+--issues} >> "$D/play-end.txt" 2>&1 || true
else
    python3 -I "$VKTORY_ROOT/greenfield/tools/loud/loud-summary.py" "$D" ${LOUD_ISSUES:+--issues} || true
fi
exit "$rc"

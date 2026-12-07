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
#                   (<run>/shot-K.ppm, K counts on over the run), N:shot is N:burst:1. Each event and its
#                   shot numbers are logged in <run>/autopress.txt. Events at the same second run in the
#                   order given; times must not go back (bad lists exit 2 before the run). Leave a burst time to finish
#                   (frames divided by the run's frame rate: about 25 fps normally, about 10 fps under validation).
#                   A shot while another is open is skipped with a warning.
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
            [ "$left" -lt -1 ] && echo "world_at: '$ev' runs $((-left)) s late (events at the same second run in the order given)"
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
            burst)
                if [[ ! $arg =~ ^[0-9]+$ ]]; then
                    echo "world_at: '$ev' needs a positive frame count" >&2
                    return 2
                fi
                frames=$((10#$arg))
                if (( frames == 0 )); then
                    echo "world_at: '$ev' needs a positive frame count" >&2
                    return 2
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
            shot)
                if (( has_arg )); then
                    echo "world_at: '$ev' does not take an argument" >&2
                    return 2
                fi
                if [ "$mode" = run ]; then
                    frames=1
                    if [ -e "$D/shot.req" ]; then
                        echo "world_at: WARNING a shot request is still open; '$ev' was skipped"
                        continue
                    fi
                    printf '%s\n' "$frames" > "$D/shot.req.tmp" && mv -f "$D/shot.req.tmp" "$D/shot.req"
                    echo "world_at: +$n s burst of $frames at $(date +%T): shot-$((shots + 1))..shot-$((shots + frames)).ppm if every frame came (vk.log 'vkback shot K' lines say)"
                    shots=$((shots + frames))
                fi
                ;;
            *)
                echo "world_at: unknown kind in '$ev' (want key, burst or shot)" >&2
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

run() {
    local autopress_pid= rc=0
    if [ "${AUTOPRESS:-1}" = 1 ]; then
        autopress > "$D/autopress.txt" 2>&1 &
        autopress_pid=$!
    fi
    if [ -n "${RUN_SECS:-}" ] && [ "$RUN_SECS" != 0 ]; then
        timeout "$RUN_SECS" "$VKTORY_ROOT/tools/proton-run.sh" "$B/victory.exe" run "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" --execute --console "$VKTORY_CONSOLE" > "$D/log.txt" 2>&1 || rc=$?
    else
        "$VKTORY_ROOT/tools/proton-run.sh" "$B/victory.exe" run "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" --execute --console "$VKTORY_CONSOLE" > "$D/log.txt" 2>&1 || rc=$?
    fi
    # On a line of its own: a killed run leaves the last log line cut.
    printf '\nEXIT %s\n' "$rc" >> "$D/log.txt"
    if [ -n "$autopress_pid" ]; then
        kill "$autopress_pid" 2>/dev/null || true
        wait "$autopress_pid" 2>/dev/null || true
    fi
    WINEPREFIX=$VKTORY_PREFIX/pfx "$VKTORY_PROTON/files/bin/wineserver" -k || true
    return "$rc"
}

# The backup, title run and restore share one GPU lock. The subshell keeps the
# restore trap inside that lock and retains the backup if a restore fails.
run_with_save() (
    if [ -n "${VKTORY_SAVE:-}" ]; then
        before=before-run-$(basename "$D")-$$
        "$VKTORY_ROOT/tools/save.sh" backup "$before" || exit $?
        trap '"$VKTORY_ROOT/tools/save.sh" restore "$before" || exit 1; rm -rf "${VKTORY_DATA:?}/saves-backup/$before" || exit 1' EXIT
        "$VKTORY_ROOT/tools/save.sh" restore "$VKTORY_SAVE" || exit $?
    fi
    run
)

echo "run folder $D (build $(cat "$B/commit.txt" 2>/dev/null || echo '?'))"
rc=0
if [ "${VKTORY_LOCK:-0}" = 1 ]; then
    export -f run autopress world_at sleep_world_at stop_world_at_timer
    export -f run_with_save
    # The lock runs the exported functions in a fresh shell. Keep the resolved
    # launcher path and options even when they came from the sourced config.
    export B D VKTORY_ROOT VKTORY_SAVE RUN_SECS AUTOPRESS WORLD_AT
    "$VKTORY_ROOT/tools/lock.sh" gpu play bash -c run_with_save || rc=$?
else
    run_with_save || rc=$?
fi
# Loud errors (AGENTS.md rule 9) and their owners go in <run>/loud.txt.
# LOUD_ISSUES=1 also checks open project issues on git.disroot.org.
python3 -I "$VKTORY_ROOT/greenfield/tools/loud/loud-summary.py" "$D" ${LOUD_ISSUES:+--issues} || true
exit "$rc"

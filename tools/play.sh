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
#                   textures filled from title memory against title memory (vk.log). Each event and its
#                   shot numbers are logged in <run>/autopress.txt. Events run in the order given, so list
#                   them by rising time; leave a burst time to finish (about frames/25 s) before the next
#                   shot event (a request made while one is open is dropped; the log warns).
#   HANG_CATCH=1    start tools/hangcatch.sh beside autopress: on a load hang (no host line for 12 s while the
#                   title still logs) it saves thread states, log tails and a winedbg backtrace to <run>/hang/ and
#                   ends the run (see that file; HANG_CATCH_TEST=N, HANG_CATCH_WINEDBG=0); its lines: <run>/hangcatch.txt
#   HANG_SCHED=1    also sample the title's threads with schedsamp.py (<run>/sched.txt)
# F9 in the game window marks a moment: a "vkback mark N" line in vk.log and the frame as <run>/shot-markN.png.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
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
    sleep 5
    until grep -aq 'EXIT [0-9]' "$L" 2>/dev/null; do
        echo Enter >> "$K"
        if [ "$(sed 's/\x1b\[[0-9;]*m//g' "$L" 2>/dev/null | grep -aoE ' [0-9]+ draws/frame' | tail -3 | awk '$1>=1000' | wc -l)" -ge 3 ]; then
            echo "autopress: in the world at $(date +%T)"
            world_at
            return 0
        fi
        sleep 2
    done
}

# WORLD_AT's events (see the top of this file), sent while the run lasts; called once the world shows.
world_at() {
    [ -n "${WORLD_AT:-}" ] || return 0
    local t0 ev n kind arg left shots=0 frames
    local -a events
    t0=$(date +%s)
    IFS=';' read -ra events <<< "$WORLD_AT"
    for ev in "${events[@]}"; do
        ev=${ev#"${ev%%[![:space:]]*}"}
        ev=${ev%"${ev##*[![:space:]]}"}
        [ -n "$ev" ] || continue
        n=${ev%%:*} kind=${ev#*:} arg=
        [[ $kind == *:* ]] && { arg=${kind#*:}; kind=${kind%%:*}; }
        [[ $n =~ ^[0-9]+$ ]] || { echo "world_at: bad time in '$ev' (want N:kind[:arg])"; continue; }
        left=$((t0 + n - $(date +%s)))
        [ "$left" -lt -1 ] && echo "world_at: '$ev' runs $((-left)) s late (events run in the order given)"
        [ "$left" -gt 0 ] && sleep "$left"
        grep -aq 'EXIT [0-9]' "$D/log.txt" 2>/dev/null && { echo "world_at: the run ended before +$n s"; return 0; }
        case $kind in
            key) printf '%s\n' "$arg" >> "$D/keys.txt"; echo "world_at: +$n s key '$arg' at $(date +%T)" ;;
            burst|shot)
                frames=${arg:-1}
                [ "$kind" = shot ] && frames=1
                [[ $frames =~ ^[1-9][0-9]*$ ]] || { echo "world_at: bad frame count in '$ev'"; continue; }
                [ -e "$D/shot.req" ] && echo "world_at: WARNING a shot request is still open; '$ev' will be dropped"
                # Written whole, then renamed: vkback reads a .req it finds empty as one frame.
                printf '%s\n' "$frames" > "$D/shot.req.tmp" && mv -f "$D/shot.req.tmp" "$D/shot.req"
                echo "world_at: +$n s burst of $frames at $(date +%T): shot-$((shots + 1))..shot-$((shots + frames)).ppm if every frame came (vk.log 'vkback shot K' lines say)"
                shots=$((shots + frames)) ;;
            texcheck)
                # vkback's trigger thread sees <shot base>.texcheck within 20 ms and compares the textures
                # filled from title memory against title memory at that present (vkback/src/texcheck.rs).
                : > "$D/shot.texcheck"
                echo "world_at: +$n s texcheck at $(date +%T) (vk.log 'texcheck' lines say what it found)" ;;
            *) echo "world_at: unknown event '$ev' (want key, burst, shot or texcheck)" ;;
        esac
    done
}

run() {
    [ "${AUTOPRESS:-1}" = 1 ] && { autopress > "$D/autopress.txt" 2>&1 & }
    [ "${HANG_CATCH:-0}" = 1 ] && { "$VKTORY_ROOT/tools/hangcatch.sh" "$D" > "$D/hangcatch.txt" 2>&1 & }
    # schedsamp.py finds this run's title by VICTORY_EXE=<run>/victory.exe in its environment (a marker only).
    [ "${HANG_SCHED:-0}" = 1 ] && { export VICTORY_EXE=$D/victory.exe; python3 -I "$VKTORY_ROOT/greenfield/tools/frec/schedsamp.py" "$D" > "$D/schedsamp.txt" 2>&1 & }
    local rc=0
    # Append mode: gamescope children that outlive the title share this descriptor; with a plain '>' their last
    # writes land at the old offset, on top of the EXIT line below, and hangcatch/autopress never see it.
    : > "$D/log.txt"
    if [ -n "${RUN_SECS:-}" ] && [ "$RUN_SECS" != 0 ]; then
        timeout "$RUN_SECS" "$VKTORY_ROOT/tools/proton-run.sh" "$B/victory.exe" run "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" --execute --console "$VKTORY_CONSOLE" >> "$D/log.txt" 2>&1 || rc=$?
    else
        "$VKTORY_ROOT/tools/proton-run.sh" "$B/victory.exe" run "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" --execute --console "$VKTORY_CONSOLE" >> "$D/log.txt" 2>&1 || rc=$?
    fi
    # On a line of its own: a killed run leaves the last log line cut.
    printf '\nEXIT %s\n' "$rc" >> "$D/log.txt"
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
    export -f run autopress world_at
    export -f run_with_save
    # The lock runs the exported functions in a fresh shell. Keep the resolved
    # launcher path and options even when they came from the sourced config.
    export B D VKTORY_ROOT VKTORY_SAVE RUN_SECS AUTOPRESS WORLD_AT
    "$VKTORY_ROOT/tools/lock.sh" gpu play bash -c run_with_save || rc=$?
else
    run_with_save || rc=$?
fi
# Loud errors (AGENTS.md rule 9) of this run, each with its owner (a docs/TASKS.md item, or an open issue when
# GH_TOKEN is set and LOUD_ISSUES=1): <run>/loud.txt. A kind printed as UNKNOWN has no owner: open an issue.
python3 -I "$VKTORY_ROOT/greenfield/tools/loud/loud-summary.py" "$D" ${LOUD_ISSUES:+--issues} || true
exit "$rc"

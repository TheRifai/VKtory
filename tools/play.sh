#!/usr/bin/env bash
# play.sh [bin dir]: runs the title on vkback with the standard switch set, for playing or a manual check.
# Each start gets a fresh run folder under VKTORY_RUNS with log.txt (the PE side) and vk.log (vkback).
#
# Env:
#   RUN_SECS=N      end the run N seconds after the world shows (default: no limit, quit the title to end).
#                   Counted from world entry, so a slow (cold) start does not eat the time in the world; the
#                   status is 124 as from `timeout`. <run>/run-secs.txt says when the world showed and what ended
#                   the run. The world is seen as autopress sees it (also with AUTOPRESS=0)
#   RUN_WAIT_SECS=N with RUN_SECS: end the run (status 124) if the world has not shown N seconds after launch
#                   (default 600: a cold first run's loading and shader work fit; a load hang does not run on)
#   AUTOPRESS=0     do not press Enter (pad A) at start-up; by default it is pressed every 2 s until the
#                   world shows (>= 1000 draws a frame three samples in a row), then you drive
#   STORE_WARM=0    skip the shader store's warm step (tools/store-warm.sh)
#   VKTORY_SAVE=<name>  start from a saved copy of the title's saves (tools/save.sh restore <name>),
#                   then put the previous saves back when the run ends
#   VKTORY_CONSOLE=series-s   run the title's Series S version (default: series-x); the console the title
#                   sees is also written to <run>/console.txt
#   MESA_SHADER_CACHE_MAX_SIZE=<size>  Mesa's shader cache limit (default here 16G; Mesa's built-in 1 GB evicts
#                   the title's compiled pipelines without a sign). The cache folder's size and the free disk
#                   are printed at start (<run>/mesa-cache.txt)
#   MEASURE=1       with VKTORY_LOCK=1: also hold the build lock for the whole run (measurement runs)
#   EXTRA_ENV="A=1 B=2"  more switches (each VKB_*/UMEM_*/VICTORY_* switch is documented where it is read;
#                   the list is greenfield/tools/policy/toggles.txt)
#   WORLD_AT="18:burst:60;40:key:L 0.5;70:key:J 0.5;90:shot"  timed input counted from the moment the
#                   world shows (needs AUTOPRESS=1), events split by ';', each N:kind[:arg] with N in seconds:
#                   N:key:<line> adds <line> to keys.txt, N:burst:<frames> shoots the next <frames> frames
#                   (<run>/shot-K.ppm, K counts on over the run), N:shot is N:burst:1. Each event and its
#                   shot numbers are logged in <run>/autopress.txt. Events run in the order given, so list
#                   them by rising time; leave a burst time to finish (about frames/25 s) before the next
#                   shot event (a request made while one is open is dropped; the log warns).
# The warm step's translator key and the run's are compared after the run (<run>/warm-key.txt): when they differ
# the run was cold, a "COLD: warm key X != run key Y" line goes to stderr and the status is 3.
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
RUN_WAIT_SECS=${RUN_WAIT_SECS:-600}
[[ ${RUN_SECS:-0} =~ ^[0-9]+$ ]] || { echo "RUN_SECS=$RUN_SECS (want whole seconds after world entry, 0 = no limit)" >&2; exit 2; }
[[ $RUN_WAIT_SECS =~ ^[1-9][0-9]*$ ]] || { echo "RUN_WAIT_SECS=$RUN_WAIT_SECS (want whole seconds, > 0)" >&2; exit 2; }

mkdir -p -- "$VKTORY_RUNS"
# Concurrent launches must never share logs, input commands, or a save backup name.
D=$(mktemp -d -- "$VKTORY_RUNS/$(date +%Y%m%d-%H%M%S)-XXXXXX")
printf '%s\n' "$VKTORY_CONSOLE" > "$D/console.txt"
cat "$B/commit.txt" > "$D/build.txt" 2>/dev/null || true

# The switches a run needs. Paths must be absolute: the title runs with another working directory.
# All of them, EXTRA_ENV included, are exported before the warm step: store-warm.sh and vk-store take the
# translator (VKB_TRANSLATE_DIR), the dxil-probe (VKB_DXIL_PROBE), the store (VKB_SHADER_STORE, VKB_LIVE_CACHE)
# and every VICTORY_* switch the translator reads (VICTORY_SHADER_LOOP_LIMIT and the rest: `translate-dir
# --fingerprint`) from this environment, and all of them key the translations (vkback shader.rs `cache_folder`):
# a switch exported after the warm step makes the warm step fill another key than the run reads.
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

# Mesa's shader cache (RADV's compiled pipelines across runs): 16 GB as other builds of the title use. Mesa's
# built-in limit is 1 GB (util/disk_cache.c, unless the distribution's build sets another), smaller than the
# title's pipelines, so it evicts without a sign and a "warm" run compiles again. The folder is Mesa's default (util/disk_cache_os.c: MESA_SHADER_CACHE_DIR, else
# XDG_CACHE_HOME, else ~/.cache; mesa_shader_cache* by cache type); its size at start goes to the run folder.
export MESA_SHADER_CACHE_MAX_SIZE=${MESA_SHADER_CACHE_MAX_SIZE:-16G}
mesa_cache() {
    local base=${MESA_SHADER_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}} d free
    echo "Mesa shader cache: MESA_SHADER_CACHE_MAX_SIZE=$MESA_SHADER_CACHE_MAX_SIZE"
    for d in "$base"/mesa_shader_cache*; do
        [ -d "$d" ] && echo "Mesa shader cache: $(du -sh -- "$d" 2>/dev/null | cut -f1) in $d"
    done
    free=$(df -BG --output=avail -- "$base" 2>/dev/null | tail -1 | tr -dc 0-9)
    echo "Mesa shader cache: ${free:-?} GB free on its disk"
    [ -n "$free" ] && [ "$free" -lt 32 ] && echo "Mesa shader cache: WARNING under 32 GB free: the cache may fill the disk"
    return 0
}
mesa_cache | tee "$D/mesa-cache.txt"

# Without Vulkan layers: vk-store makes a Vulkan instance to read the device (the key's host part), and a
# validation layer set for the run would write into the run's validation log. Layers are not in the key.
env -u VK_INSTANCE_LAYERS -u VK_LOADER_LAYERS_ENABLE "$(dirname "$0")/store-warm.sh" "$B" > "$D/store-warm.txt" 2>&1 || echo "store warm failed (see $D/store-warm.txt); the run translates on its own"
# "N stale of M": of the M wanted shaders that have a container, N were not in the key's database yet and the
# warm step translated them (or found them untranslatable). 0 stale = the run starts warm.
warm_stale() {
    local l wanted none cached
    l=$(grep -a '^vk-store warm:' "$D/store-warm.txt" 2>/dev/null | head -1) || true
    wanted=$(grep -oE '^vk-store warm: [0-9]+ shaders wanted' <<< "$l" | grep -oE '[0-9]+') || true
    none=$(grep -oE '[0-9]+ without a container' <<< "$l" | grep -oE '^[0-9]+') || true
    cached=$(grep -oE '[0-9]+ already translated' <<< "$l" | grep -oE '^[0-9]+') || true
    if [ -n "$wanted" ] && [ -n "$none" ] && [ -n "$cached" ]; then
        echo "store warm: $((wanted - none - cached)) stale of $((wanted - none)) ($(grep -aoE 'tr-[0-9a-f]{16}' <<< "$l" | head -1))"
    else
        echo "store warm: stale count unknown (no 'vk-store warm:' line in $D/store-warm.txt)"
    fi
}
[ "${STORE_WARM:-1}" = 0 ] || warm_stale | tee -a "$D/store-warm.txt"

# warm_key_check: the translator key the warm step filled (store-warm.txt) against the one the run read (vk.log:
# "shader cache tr-<key>"). The run's key is computed inside the renderer, on the run's device and environment,
# so the two are compared after the run. Written to <run>/warm-key.txt; a key that differs is a cold run (every
# shader translated during play): "COLD: ..." on stderr and in that file, and play.sh exits 3.
warm_key_check() {
    local f=$D/warm-key.txt warm run
    warm=$(grep -a '^vk-store warm:' "$D/store-warm.txt" 2>/dev/null | grep -aoE 'tr-[0-9a-f]{16}' | head -1 || true)
    run=$(grep -aoE 'shader cache tr-[0-9a-f]{16}' "$D/vk.log" 2>/dev/null | head -1 | sed 's/^shader cache //' || true)
    if [ "${STORE_WARM:-1}" = 0 ]; then
        echo "warm key: none (STORE_WARM=0); run key ${run:-not in vk.log}" > "$f"
    elif [ -z "$warm" ]; then
        echo "warm key: none (the warm step failed, see store-warm.txt); run key ${run:-not in vk.log}" > "$f"
    elif [ -z "$run" ]; then
        echo "warm key $warm; run key not in vk.log (the renderer did not start?)" > "$f"
    elif [ "$warm" = "$run" ]; then
        echo "warm key $warm = run key $run" > "$f"
    else
        echo "COLD: warm key $warm != run key $run (the warm step and the run had different translator switches: the run did not read what the warm step translated, and translated during play what no earlier run had put under $run)" | tee "$f" >&2
        return 1
    fi
    cat "$f"
}

# The world shows: >= 1000 draws a frame in the last three stats lines of log.txt.
in_world() {
    [ "$(sed 's/\x1b\[[0-9;]*m//g' "$D/log.txt" 2>/dev/null | grep -aoE ' [0-9]+ draws/frame' | tail -3 | awk '$1>=1000' | wc -l)" -ge 3 ]
}

autopress() {
    local L=$D/log.txt K=$D/keys.txt
    sleep 5
    until grep -aq 'EXIT [0-9]' "$L" 2>/dev/null; do
        echo Enter >> "$K"
        if in_world; then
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
            *) echo "world_at: unknown event '$ev' (want key, burst or shot)" ;;
        esac
    done
}

# RUN_SECS's clock (see the top of this file), beside the title: waits for the world (at most RUN_WAIT_SECS after
# launch), then RUN_SECS more, then ends the run through `timeout` (process $1), which passes the TERM on to the
# title's process group as its own timeout would. Writes "ended: ..." before it ends the run; run() reads it.
run_limit() {
    local pid=$1 t0 tw now
    t0=$(date +%s)
    while kill -0 "$pid" 2>/dev/null; do
        now=$(date +%s)
        if [ -z "${tw:-}" ]; then
            if in_world; then
                tw=$now
                echo "world at $(date -d "@$tw" +%T) (+$((tw - t0)) s after launch); the run ends at +$RUN_SECS s from there"
            elif [ $((now - t0)) -ge "$RUN_WAIT_SECS" ]; then
                echo "ended: no world $RUN_WAIT_SECS s after launch (RUN_WAIT_SECS)"
                kill -TERM "$pid" 2>/dev/null
                return 0
            fi
        elif [ $((now - tw)) -ge "$RUN_SECS" ]; then
            echo "ended: $RUN_SECS s after world entry (RUN_SECS) at $(date +%T)"
            kill -TERM "$pid" 2>/dev/null
            return 0
        fi
        sleep 2
    done
}

run() {
    [ "${AUTOPRESS:-1}" = 1 ] && { autopress > "$D/autopress.txt" 2>&1 & }
    local rc=0 pid lim
    local -a title=("$VKTORY_ROOT/tools/proton-run.sh" "$B/victory.exe" run "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" --execute --console "$VKTORY_CONSOLE")
    if [ -n "${RUN_SECS:-}" ] && [ "$RUN_SECS" != 0 ]; then
        # `timeout` with a ceiling well past both limits: run_limit ends the run; the ceiling only guards a
        # run_limit that died.
        timeout "$((RUN_WAIT_SECS + RUN_SECS + 120))" "${title[@]}" > "$D/log.txt" 2>&1 &
        pid=$!
        run_limit "$pid" > "$D/run-secs.txt" 2>&1 &
        lim=$!
        wait "$pid" || rc=$?
        kill "$lim" 2>/dev/null || true
        wait "$lim" 2>/dev/null || true
        grep -q '^ended:' "$D/run-secs.txt" && rc=124
    else
        "${title[@]}" > "$D/log.txt" 2>&1 || rc=$?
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
    export -f run autopress world_at in_world run_limit
    export -f run_with_save
    # The lock runs the exported functions in a fresh shell. Keep the resolved
    # launcher path and options even when they came from the sourced config.
    export B D VKTORY_ROOT VKTORY_SAVE RUN_SECS RUN_WAIT_SECS AUTOPRESS WORLD_AT
    "$VKTORY_ROOT/tools/lock.sh" gpu play bash -c run_with_save || rc=$?
else
    run_with_save || rc=$?
fi
# Loud errors (AGENTS.md rule 9) of this run, each with its owner (a docs/TASKS.md item, or an open issue when
# GH_TOKEN is set and LOUD_ISSUES=1): <run>/loud.txt. A kind printed as UNKNOWN has no owner: open an issue.
python3 -I "$VKTORY_ROOT/greenfield/tools/loud/loud-summary.py" "$D" ${LOUD_ISSUES:+--issues} || true
# A cold run fails loudly (status 3) even when the title ran its time: its frame times are not a warm run's.
if ! warm_key_check && { [ "$rc" = 0 ] || [ "$rc" = 124 ]; }; then rc=3; fi
exit "$rc"

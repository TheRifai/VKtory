#!/usr/bin/env bash
# measure.sh <save> [bin dir] [world seconds]: record one locked, scene-relative run.
# RUN_SECS: seconds in the world before the run ends (play.sh counts them from world entry; default the window
# + 20 s); RUN_WAIT_SECS bounds the wait for the world (play.sh). The report requires the full world window.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
save=${1:?usage: measure.sh <save> [bin dir] [world seconds]}
build=${2:-$VKTORY_BIN}
seconds=${3:-140}
[[ $# -le 3 && $seconds =~ ^[1-9][0-9]*$ ]] || {
    echo "usage: measure.sh <save> [bin dir] [positive world seconds]" >&2
    exit 2
}

run_root=$(realpath -m -- "$VKTORY_RUNS")
mkdir -p -- "$run_root"
export VKTORY_RUNS
VKTORY_RUNS=$(mktemp -d -- "$run_root/measure-$(date +%Y%m%d-%H%M%S)-XXXXXX")
export VKTORY_ROOT VKTORY_CONFIG
export VKTORY_SAVE="$save" VKTORY_LOCK=1 MEASURE=1 AUTOPRESS=1 RUN_SECS=${RUN_SECS:-$((seconds + 20))}
[[ $RUN_SECS =~ ^[1-9][0-9]*$ ]] && (( RUN_SECS >= seconds )) || {
    echo "measure.sh: RUN_SECS must be whole seconds after world entry, at least the window ($seconds)" >&2
    exit 2
}
export VKB_LAT="$VKTORY_RUNS/lat.txt"

code=0
"$VKTORY_ROOT/tools/play.sh" "$build" || code=$?
shopt -s nullglob
runs=("$VKTORY_RUNS"/20*/)
if (( ${#runs[@]} == 1 )) && [ -f "$VKB_LAT" ]; then
    run=${runs[0]%/}
    mv -- "$VKB_LAT" "$run/lat.txt"
fi
# 3: play.sh's warm-key check found a cold run, or one the warm step did not warm. The report is still made,
# with the COLD or NOT WARMED line on top.
if [ "$code" != 0 ] && [ "$code" != 124 ] && [ "$code" != 3 ]; then
    echo "measure.sh: launch failed (status $code); see $VKTORY_RUNS" >&2
    exit "$code"
fi
if [ -z "${run:-}" ] || [ ! -s "$run/lat.txt" ]; then
    echo "measure.sh: no latency trace; see $VKTORY_RUNS" >&2
    exit 1
fi
cold=0
[ "$code" = 3 ] && grep -aqE '^(COLD|NOT WARMED):' "$run/warm-key.txt" 2>/dev/null && cold=1
if [ "$code" = 3 ] && [ "$cold" = 0 ]; then
    echo "measure.sh: launch failed (status 3); see $VKTORY_RUNS" >&2
    exit 3
fi
{
    [ "$cold" = 1 ] && grep -aE '^(COLD|NOT WARMED):' "$run/warm-key.txt"
    python3 -I "$VKTORY_ROOT/greenfield/tools/frec/frames.py" "$run" 0 "$seconds" \
        --require-world --no-perf -n 0
} | tee "$run/report.txt"
if [ "$cold" = 1 ]; then
    echo "measure.sh: cold run (the warm step filled another translator key or none, see $run/warm-key.txt)" >&2
    exit 3
fi

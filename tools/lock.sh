#!/usr/bin/env bash
# lock.sh build|gpu <label> <command...>: run a command under a machine-wide lock (optional).
#
#   build: one CPU-heavy job at a time (cargo builds, whole-store shader translations, test suites),
#          at low priority (nice 19, ionice idle). Several parallel builds on one machine (load 17 on
#          16 cores) made a measurement run's frame times useless.
#   gpu:   one game run on the GPU at a time; with MEASURE=1 it also holds the build lock for the
#          whole run, so no build or translation competes with a measurement.
#
# The lock files live in VKTORY_LOCK_DIR (default ${XDG_RUNTIME_DIR:-/tmp}/vktory-lock). The holder
# (label, pid, start time) is written next to each lock, so a waiting job can say what it waits for.
set -uo pipefail
kind=${1:?usage: lock.sh build|gpu <label> <command...>}
label=${2:?usage: lock.sh build|gpu <label> <command...>}
shift 2
DIR=${VKTORY_LOCK_DIR:-${XDG_RUNTIME_DIR:-/tmp}/vktory-lock}
mkdir -p "$DIR" || exit 1

take() { # take <fd> <name>
    local fd=$1 name=$2 status=0
    # Only the internal descriptor number is interpolated into the command.
    eval 'exec '"$fd"'>"$DIR/$name.lock"' || return 1
    flock --nonblock --conflict-exit-code 75 "$fd" || status=$?
    if [ "$status" = 75 ]; then
        echo "lock.sh: waiting for the $name lock, held by: $(cat "$DIR/$name.holder" 2>/dev/null)" >&2
        flock "$fd" || return 1
    elif [ "$status" != 0 ]; then
        return "$status"
    fi
    echo "$label pid=$$ since=$(date -Is)" > "$DIR/$name.holder"
}

# held <command...>: run the command under the lock and wait for its end. It runs in the background so that a TERM,
# HUP or INT sent to this script (a process-group signal, the queue stopping) is passed on to it as TERM and this
# script keeps waiting: the lock is let go only when the command has ended (play.sh: the title ended and the save
# put back). Before 2026-12-08 such a signal ended this script at once and freed the lock while its command still ran.
# The command gets INT and QUIT back (bash starts background commands with them ignored), so a Ctrl-C still reaches
# a build's whole tree (cargo, rustc, the linker) as before; it keeps stdin (a background command would get
# /dev/null). child and got are global: the trap stays set after held returns, under set -u.
child= got=
held() {
    local status
    trap 'got=1; [ -z "$child" ] || kill -TERM "$child" 2>/dev/null || true' TERM HUP INT
    { trap - INT QUIT; exec "$@"; } 8>&- 9>&- <&0 &
    child=$!
    [ -z "$got" ] || kill -TERM "$child" 2>/dev/null || true     # a signal before child was known
    # wait returns early when a trapped signal comes; wait on while the child runs (a zombie has ended). The last
    # wait gives the child's own status (bash keeps it for a child already reaped).
    while [[ $(cat "/proc/$child/stat" 2>/dev/null) == *") "[!Z]" "* ]]; do wait "$child"; done
    wait "$child"; status=$?
    child=
    return "$status"
}

case "$kind" in
build)
    take 9 build || exit $?
    held nice -n 19 ionice -c3 "$@"
    status=$?
    : > "$DIR/build.holder"
    exit "$status"
    ;;
gpu)
    take 9 gpu || exit $?
    if [ "${MEASURE:-0}" = 1 ]; then
        if ! take 8 build; then
            : > "$DIR/gpu.holder"
            exit 1
        fi
    fi
    held "$@"
    status=$?
    : > "$DIR/gpu.holder"
    [ "${MEASURE:-0}" = 1 ] && : > "$DIR/build.holder"
    exit "$status"
    ;;
*)
    echo "lock.sh: unknown lock '$kind' (build or gpu)" >&2
    exit 2
    ;;
esac

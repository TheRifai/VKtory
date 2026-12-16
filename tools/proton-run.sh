#!/usr/bin/env bash
# proton-run.sh <windows exe> [args...]: runs a Windows executable under the configured Proton's Wine
# (VKTORY_PROTON, VKTORY_PREFIX from vktory.conf). Creates the prefix on the first run.
#
#   tools/proton-run.sh "$VKTORY_BIN/victory.exe" run "$VKTORY_GAME_DIR/$VKTORY_TITLE_EXE" --execute
#
# As cargo's test runner for the Windows target (the first argument is the test exe):
#   CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER=$PWD/tools/proton-run.sh \
#       cargo xwin test -p victory-shader --target x86_64-pc-windows-msvc
set -euo pipefail
. "$(dirname "$0")/lib.sh"
need "$VKTORY_PROTON/files/bin/wine" "Proton (VKTORY_PROTON)"

# Without a display Wine waits forever at its first window-system call (prefix creation, a D3D12
# device): run in a headless gamescope. winebus.sys off: its winedevice.exe outlives the wineserver,
# and gamescope waits for it. gamescope's exit status is not the child's, so the child writes it.
# Its window is the native 3840x2160 (VKTORY_HEADLESS_SIZE=WxH to change it): gamescope's own default
# is 1280x720, which every scripted run had from 2026-12-05 on (the runners unset DISPLAY), so their
# shots were scaled down and picture checks could not see in-block detail.
if [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    command -v gamescope >/dev/null || { echo "no display and no gamescope: Wine would wait forever" >&2; exit 1; }
    size=${VKTORY_HEADLESS_SIZE:-3840x2160}
    [[ $size =~ ^([0-9]+)x([0-9]+)$ ]] || { echo "VKTORY_HEADLESS_SIZE=$size: want WxH" >&2; exit 1; }
    w=${BASH_REMATCH[1]} h=${BASH_REMATCH[2]}
    status=$(mktemp)
    trap 'rm -f "$status"' EXIT
    VKTORY_STATUS="$status" WINEDLLOVERRIDES="winebus.sys=d;${WINEDLLOVERRIDES:-}" \
        gamescope --backend headless -w "$w" -h "$h" -W "$w" -H "$h" -- "$0" "$@" || true
    rc=$(cat "$status")
    exit "${rc:-1}"
fi

# With a lifted frame rate (the values of victory-loader's frame_rate.rs) one blit slot drops finished frames: the
# blit ring goes on with it (vkback present/ring.rs). Set by hand, the ring's switch is obeyed.
rate=${VICTORY_FRAME_RATE:-off} lifted=
case "$rate" in
    uncapped|clock-only) lifted=1 ;;
    [1-9][0-9]|[1-9][0-9][0-9]) if [ "$rate" -ge 31 ] && [ "$rate" -le 240 ]; then lifted=1; fi ;;
esac
if [ -n "$lifted" ]; then
    if [ -z "${VKB_BLIT_RING+set}" ]; then
        export VKB_BLIT_RING=1
        echo "INFO VICTORY_FRAME_RATE=$rate: VKB_BLIT_RING=1 goes with it, so that finished frames are shown"
    elif [ "$VKB_BLIT_RING" = 0 ]; then
        echo "WARN VICTORY_FRAME_RATE=$rate with VKB_BLIT_RING=0: many finished frames will be dropped, not shown" >&2
    fi
fi

# The load_probe integration test needs a Windows DLL from a separate Cargo workspace.
# Build it on the host in its own target dir, separate from the outer Cargo target directory.
exe=${1:-}
probe_target=
case "${exe##*/}" in
    load_probe-*.exe)
        probe_target="$(dirname "$(realpath -- "$exe")")/hle-probe"
        cargo xwin build --locked --jobs 6 --target x86_64-pc-windows-msvc \
            --manifest-path "$VKTORY_ROOT/tests/fixtures/hle-probe/Cargo.toml" --target-dir "$probe_target"
        ;;
esac

if [ ! -f "$VKTORY_PREFIX/pfx/system.reg" ]; then
    mkdir -p "$VKTORY_PREFIX"
    STEAM_COMPAT_DATA_PATH="$VKTORY_PREFIX" \
    STEAM_COMPAT_CLIENT_INSTALL_PATH="${STEAM_COMPAT_CLIENT_INSTALL_PATH:-$VKTORY_DATA}" \
    SteamAppId=0 SteamGameId=0 \
        python3 "$VKTORY_PROTON/proton" run cmd /c exit >/dev/null 2>&1 || true
fi

export WINEPREFIX="$VKTORY_PREFIX/pfx"
export WINEDLLOVERRIDES="d3d12,d3d12core,dxgi,d3d11,d3d10core=n,b;${WINEDLLOVERRIDES:-}"
export WINEDEBUG="${WINEDEBUG:--all}"
export WINEFSYNC=1
if [ -n "$probe_target" ]; then
    probe_dll="$probe_target/x86_64-pc-windows-msvc/debug/hle_probe.dll"
    need "$probe_dll" "hle-probe fixture DLL"
    VKTORY_HLE_PROBE_DLL=$("$VKTORY_PROTON/files/bin/wine" winepath.exe -w "$probe_dll")
    export VKTORY_HLE_PROBE_DLL="${VKTORY_HLE_PROBE_DLL%$'\r'}"
fi
if [ -n "${VKTORY_STATUS:-}" ]; then
    rc=0
    "$VKTORY_PROTON/files/bin/wine" "$@" || rc=$?
    echo "$rc" > "$VKTORY_STATUS"
    exit "$rc"
fi
exec "$VKTORY_PROTON/files/bin/wine" "$@"

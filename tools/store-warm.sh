#!/usr/bin/env bash
# store-warm.sh [bin dir]: the shader store's warm step before a run (vkback shaderstore.rs, vk-store).
# Translates every shader the store has recorded (VKB_SHADER_STORE, default ~/.local/share/victory/shader-store)
# with this build's translate-dir and dxil-probe into the translator key's database, which the run reads directly.
# Seconds once the key's database is filled; a whole-store translation (minutes) for a new translator build.
# The first run of a build without it still works: shaders are translated during the run (an on-screen counter
# shows the progress) and recorded for the next warm step. STORE_WARM=0 skips it.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
B=$(realpath -m "${1:-$VKTORY_BIN}")
[ "${STORE_WARM:-1}" = 0 ] && { echo "store warm skipped (STORE_WARM=0)"; exit 0; }
need "$B/vk-store" "vk-store (tools/build.sh)"
need "$B/translate-dir" "translate-dir (tools/build.sh)"
export VKB_TRANSLATE_DIR=${VKB_TRANSLATE_DIR:-$B/translate-dir}
export VKB_DXIL_PROBE=${VKB_DXIL_PROBE:-$VKTORY_DATA/vkback/dxil-probe}
need "$VKB_DXIL_PROBE" "dxil-probe (tools/build-dxil-probe.sh)"
export VICTORY_SHADER_LOOP_LIMIT=${VICTORY_SHADER_LOOP_LIMIT:-4096}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
heavy store-warm "$B/vk-store" warm "$T/vk"

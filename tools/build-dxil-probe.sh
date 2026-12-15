#!/usr/bin/env bash
# build-dxil-probe.sh: builds dxil-probe (greenfield/vkback/tools/probe.cpp), the DXIL -> SPIR-V step of
# the shader pipeline, against dxil-spirv at the commit vkback is tested with, and installs it where
# vkback-unix looks by default: $VKTORY_DATA/vkback/dxil-probe (override at run time: VKB_DXIL_PROBE).
#
# Needs: git, cmake, ninja (or make), a C++17 compiler, network access for the first clone.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
# The dxil-spirv commit vkback's translations are tested with. A different commit changes the
# SPIR-V; shader caches are keyed by the bytes of dxil-probe and of the library it loads, so they
# rebuild on their own.
DXIL_SPIRV_COMMIT=${DXIL_SPIRV_COMMIT:-b540c8a2484eecc7c2155994c806bbd8a8706f41}
DEPS=$VKTORY_DATA/deps
SRC=$DEPS/dxil-spirv
mkdir -p "$DEPS" "$VKTORY_DATA/vkback"

if [ ! -d "$SRC/.git" ]; then
    git clone https://github.com/HansKristian-Work/dxil-spirv.git "$SRC"
fi
git -C "$SRC" fetch --quiet origin || true
git -C "$SRC" checkout --quiet "$DXIL_SPIRV_COMMIT"
git -C "$SRC" submodule update --init --recursive

heavy dxil-spirv cmake -S "$SRC" -B "$SRC/build" -DCMAKE_BUILD_TYPE=Release
heavy dxil-spirv cmake --build "$SRC/build" --parallel "$VKTORY_JOBS"

OUT=$VKTORY_DATA/vkback/dxil-probe
heavy dxil-probe g++ -O2 -std=c++17 "$VKTORY_ROOT/greenfield/vkback/tools/probe.cpp" \
    -I"$SRC" -L"$SRC/build" -ldxil-spirv-c-shared -Wl,-rpath,"$SRC/build" -o "$OUT"
echo "installed $OUT (dxil-spirv $DXIL_SPIRV_COMMIT)"

#!/usr/bin/env bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="$(mktemp "${TMPDIR:-/tmp}/emucap-dolphin-record-window.XXXXXX")"
trap 'rm -f "$out"' EXIT
"${CXX:-c++}" -std=c++20 -fno-exceptions -pthread -Wall -Wextra -Werror -I"$here" \
  -isystem "${EMUCAP_DOLPHIN_WORK:-$here/work}/dolphin-src/Externals/tinygltf/tinygltf" \
  "$here/EmuCapRecordWindowTest.cpp" -o "$out"
"$out"

# The packaged source contains the tested wire layout, even when the workstation
# still uses an earlier installed native build.
fixture="$(mktemp -d "${TMPDIR:-/tmp}/emucap-dolphin-wii-test.XXXXXX")"
trap 'rm -f "$out"; rm -rf "$fixture"' EXIT
export LC_ALL=C
for patch in "$here"/patches/*.patch; do
  git -C "$fixture" apply --include=Source/Core/Core/EmuCapWiiACL.h "$patch"
done
source_core="$fixture/Source/Core"
"${CXX:-c++}" -std=c++20 -Wall -Wextra -Werror -I"$source_core" "$here/WiiACLTest.cpp" -o "$out"
"$out"

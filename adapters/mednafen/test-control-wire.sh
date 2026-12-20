#!/usr/bin/env bash
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/emucap-mednafen-wire.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
CACHE="$(bash "$HERE/fetch-json.sh" --cache "${EMUCAP_MEDNAFEN_WORK:-$HERE/work}")"
# The cache key follows the lock and a hit must still verify the full digest.
probe="$TMP/header cache"
mkdir "$probe"
cp "$CACHE" "$probe/"
hit="$(bash "$HERE/fetch-json.sh" --cache "$probe")"
[ "$hit" = "$probe/${CACHE##*/}" ]
printf 'corrupt' > "$hit"
if bash "$HERE/fetch-json.sh" --cache "$probe" >"$TMP/out" 2>"$TMP/err"; then
  echo "ERROR: accepted a corrupt JSON header" >&2
  exit 1
fi
[ ! -s "$TMP/out" ]
grep -q 'cached JSON header checksum mismatch' "$TMP/err"

cp "$CACHE" "$TMP/emucap_json.hpp"
"${CXX:-c++}" -std=c++11 -Wall -Wextra -Werror -fsanitize=address,undefined \
  -fno-omit-frame-pointer -I"$TMP" "$HERE/emucap_control_wire_test.cpp" -o "$TMP/test"
"$TMP/test"
"${CXX:-c++}" -std=c++11 -Wall -Wextra -Werror -fsanitize=address,undefined \
  -fno-omit-frame-pointer -I"$TMP" "$HERE/emucap_input_request_test.cpp" -o "$TMP/input"
"$TMP/input"
echo '[mednafen-wire] strict structure, identities, input preflight and request routing passed'

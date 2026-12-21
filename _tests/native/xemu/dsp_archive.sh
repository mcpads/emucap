#!/usr/bin/env bash
# Exercise the same release selection and checksum gates without a network.
set -euo pipefail
root="$(cd "$(dirname "$0")/../../.." && pwd)"
. "$root/adapters/xemu/stage-dsp.sh"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
test "$(xemu_dsp_target native Linux x86_64)" = x86_64-unknown-linux-gnu
test "$(xemu_dsp_target native Darwin arm64)" = aarch64-apple-darwin
test "$(xemu_dsp_target native Windows AMD64)" = x86_64-pc-windows-gnu
test -z "$(xemu_dsp_target native FreeBSD amd64)"
target="$(xemu_dsp_target win64-cross Linux aarch64)"
test "$target" = x86_64-pc-windows-gnu

expected="$work/dsp56300-0.1.3-$target.tar.gz"
PYTHON=mock_download
mock_download() {
  test "$3" = "https://github.com/xemu-project/dsp56300/releases/download/v0.1.3/${expected##*/}" || return 1
  echo checked >"$4"
  echo called >>"$work/fetches"
}
sha256_file() {
  grep -qx checked "$1" && echo ff031c6daf89f4c2c78a5943920bf483b044e8ec805feaf1efe32c80f991b09c
}
echo "project('dsp56300', version: '0.1.3')" >"$work/meson.build"
test "$(xemu_stage_dsp "$work" "$target")" = "$expected"
test "$(xemu_stage_dsp "$work" "$target")" = "$expected"
echo damaged >"$expected"
if xemu_stage_dsp "$work" "$target" 2>"$work/error"; then exit 1; fi
grep -q 'Incorrect SHA-256' "$work/error"
rm "$expected"
ln -s "$work/missing" "$expected"
if xemu_stage_dsp "$work" "$target" 2>"$work/error"; then exit 1; fi
grep -q 'symlink' "$work/error"
rm "$expected"
echo "project('dsp56300', version: '99.0.0')" >"$work/meson.build"
if xemu_stage_dsp "$work" "$target" 2>"$work/error"; then exit 1; fi
grep -q 'version changed' "$work/error"
test "$(cat "$work/fetches")" = called

echo "project('dsp56300', version: '0.1.3')" >"$work/meson.build"
sha256_file() { echo bad; }
if xemu_stage_dsp "$work" "$target" 2>"$work/error"; then exit 1; fi
grep -q 'Incorrect SHA-256' "$work/error"
test ! -e "$expected"
test -z "$(find "$work" -name '.dsp.*' -print -quit)"
echo 'xemu DSP selection and checksum tests passed'

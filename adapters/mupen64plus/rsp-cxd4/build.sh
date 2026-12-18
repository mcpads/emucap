#!/usr/bin/env bash
# Build only the optional RSP interpreter from its pinned source archive.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "$here/upstream.lock"
. "$here/../upstream.lock"
. "$here/../../_common/build-lock.sh"
root="${EMUCAP_M64P_WORK:-$here/../work}/mupen64plus-bundle-src-$M64P_VERSION"
dst="${EMUCAP_RSP_CXD4_OUTPUT:-$root/test/rsp-cxd4}"
mkdir -p "$dst"
emucap_acquire_build_lock "$dst/.build.lock" "Mupen64Plus cxd4"
tmp="$(mktemp -d "$dst/.build.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
archive="$tmp/source.tar.gz"
if [ -n "${EMUCAP_RSP_CXD4_ARCHIVE:-}" ]; then
  cp "$EMUCAP_RSP_CXD4_ARCHIVE" "$archive"
else
  curl -fsSL "https://codeload.github.com/mupen64plus/mupen64plus-rsp-cxd4/tar.gz/$RSP_COMMIT" -o "$archive"
fi
check_sha() { python3 -c 'import hashlib,sys;sys.exit(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest()!=sys.argv[2])' "$1" "$2"; }
check_sha "$archive" "$RSP_ARCHIVE_SHA256"
check_sha "$here/0001-observe-serviced-imem-and-hle-routes.patch" "$RSP_PATCH_SHA256"
check_sha "$here/0002-initialize-repeatable-rsp-registers.patch" "$RSP_POWER_ON_PATCH_SHA256"
check_sha "$here/0003-record-native-rsp-task-spans.patch" "$RSP_TASK_PATCH_SHA256"
check_sha "$here/0004-record-compact-rsp-task-blocks.patch" "$RSP_BLOCK_PATCH_SHA256"
check_sha "$here/../../_common/emucap_instruction_block.h" "$RSP_EIB_HEADER_SHA256"
tar xzf "$archive" -C "$tmp"
source_root="$tmp/mupen64plus-rsp-cxd4-$RSP_COMMIT"
patch -d "$source_root" -p1 <"$here/0001-observe-serviced-imem-and-hle-routes.patch"
patch -d "$source_root" -p1 <"$here/0002-initialize-repeatable-rsp-registers.patch"
patch -d "$source_root" -p1 <"$here/0003-record-native-rsp-task-spans.patch"
patch -d "$source_root" -p1 <"$here/0004-record-compact-rsp-task-blocks.patch"
cp "$here/../../_common/emucap_instruction_block.h" "$source_root/"
# Use only the pinned core archive for the public ABI headers.
core_archive="${EMUCAP_M64P_WORK:-$here/../work}/mupen64plus-bundle-src-$M64P_VERSION.tar.gz"
check_sha "$core_archive" "$M64P_BUNDLE_SHA256"
tar -xzf "$core_archive" -C "$tmp" "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/api"
case "$(uname -s)" in
  Darwin) name=mupen64plus-rsp-cxd4.dylib ;;
  Linux) name=mupen64plus-rsp-cxd4.so ;;
  MINGW*)
    # The plugin runs in an isolated directory without the MinGW runtime DLLs.
    name=mupen64plus-rsp-cxd4.dll
    export LOADLIBES="-static -static-libgcc -static-libstdc++ ${LOADLIBES:-}"
    ;;
  *) echo 'unsupported RSP host' >&2; exit 1 ;;
esac
make -C "$source_root/projects/unix" -j2 all APIDIR="$tmp/mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/api" NEON=0 SSE=none
cp "$source_root/projects/unix/$name" "$tmp/$name"
python3 - "$tmp/$name" "$RSP_COMMIT" "$RSP_ARCHIVE_SHA256" "$RSP_PATCH_SHA256" "$RSP_POWER_ON_PATCH_SHA256" "$RSP_TASK_PATCH_SHA256" "$RSP_BLOCK_PATCH_SHA256" "$RSP_EIB_HEADER_SHA256" <<'PY'
from pathlib import Path
import hashlib,json,sys
p=Path(sys.argv[1])
(p.parent/'emucap-rsp-cxd4.json').write_text(json.dumps(dict(plugin='mupen64plus-rsp-cxd4',commit=sys.argv[2],archive_sha256=sys.argv[3],patch_sha256=sys.argv[4],power_on_patch_sha256=sys.argv[5],task_patch_sha256=sys.argv[6],block_patch_sha256=sys.argv[7],block_header_sha256=sys.argv[8],binary_sha256=hashlib.sha256(p.read_bytes()).hexdigest()),indent=2)+'\n')
PY
mv "$tmp/$name" "$dst/$name"
mv "$tmp/emucap-rsp-cxd4.json" "$dst/emucap-rsp-cxd4.json"

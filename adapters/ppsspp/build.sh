#!/usr/bin/env bash
# Build PPSSPPHeadless from a pinned PPSSPP commit for the emucap PSP adapter.
set -euo pipefail
if [ "${EMUCAP_PPSSPP_REQUIRE_GUI:-0}" = 1 ] && [ "${EMUCAP_PPSSPP_BUILD_GUI:-1}" = 0 ]; then
  echo "ERROR: GUI is required but disabled" >&2
  exit 1
fi
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/../_common/build-lock.sh"
. "$HERE/upstream.lock"
PPSSPP_COMMIT="${EMUCAP_PPSSPP_COMMIT:-$PPSSPP_COMMIT}"
ppsspp_patch_list() {
  local LC_ALL=C
  PATCHES=("$HERE"/patches/*.patch)
}
ppsspp_patch_list
[ "${PATCHES[0]##*/}" = "0000-baseline.patch" ] && [ -s "${PATCHES[0]}" ] || {
  echo "ERROR: missing PPSSPP baseline patch" >&2
  exit 1
}
if command -v shasum >/dev/null 2>&1; then
  ACTUAL_PATCHSET_SHA256="$(cat "${PATCHES[@]}" | shasum -a 256 | awk '{print $1}')"
elif command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_PATCHSET_SHA256="$(cat "${PATCHES[@]}" | sha256sum | awk '{print $1}')"
else
  echo "ERROR: shasum or sha256sum is required" >&2
  exit 1
fi
if [ "${1:-}" = "--print-patchset" ]; then
  printf '%s\n' "$ACTUAL_PATCHSET_SHA256"
  exit 0
fi
[ "$ACTUAL_PATCHSET_SHA256" = "$PPSSPP_PATCHSET_SHA256" ] || {
  echo "ERROR: PPSSPP patch stack does not match upstream.lock" >&2
  exit 1
}
WORK_INPUT="${EMUCAP_PPSSPP_WORK:-$HERE/work}"
[ ! -L "$WORK_INPUT" ] || { echo "ERROR: PPSSPP work path must not be a symlink: $WORK_INPUT" >&2; exit 1; }
mkdir -p "$WORK_INPUT"
WORK="$(cd "$WORK_INPUT" && pwd -P)"
emucap_acquire_build_lock "${EMUCAP_BUILD_LOCK:-$WORK/.build.lock}" "PPSSPP"
# macOS: force Apple clang (homebrew LLVM breaks libc++).
if [ "$(uname)" = "Darwin" ]; then export CC=/usr/bin/clang CXX=/usr/bin/clang++; fi
# emucap ALWAYS builds inside its own work tree ($WORK/ppsspp), never in a caller-supplied checkout.
# EMUCAP_PPSSPP_SRC (like FLYCAST_SRC) is READ-ONLY input: it only supplies the `git clone` origin so
# the initial clone skips the network. The pinned checkout, the emucap patch stack, and the build all
# happen only in $SRC — the supplied checkout is never patched or built in.
SRC="$WORK/ppsspp"
ORIGIN="${EMUCAP_PPSSPP_SRC:-$PPSSPP_REPO}"
[ ! -L "$SRC" ] || { echo "ERROR: PPSSPP source must not be a symlink: $SRC" >&2; exit 1; }
if [ ! -d "$SRC/.git" ]; then git clone --recurse-submodules "$ORIGIN" "$SRC"; fi
if ! git -C "$SRC" cat-file -e "$PPSSPP_COMMIT^{commit}" 2>/dev/null; then
  git -C "$SRC" fetch origin "$PPSSPP_COMMIT"
fi
# This owned checkout is rebuilt from the lock, including when a previous pin was patched.
git -C "$SRC" checkout --detach --force "$PPSSPP_COMMIT"
git -C "$SRC" submodule update --init --recursive
# Older builds left these four additions untracked. Future patch-created
# files are indexed so checkout --force resets them without a broad clean.
git -C "$SRC" clean -fq -- Core/Debugger/WebSocket/SaveStateSubscriber.cpp \
  Core/Debugger/WebSocket/SaveStateSubscriber.h Core/EmucapPacing.h Core/MIPS/EmucapDispatch.h
for p in "${PATCHES[@]}"; do
  echo "→ applying $(basename "$p")"
  git -C "$SRC" apply --index "$p"
done
# HEADLESS=ON adds the PPSSPPHeadless target *alongside* the default desktop GUI target
# (PPSSPPSDL) — the two are not mutually exclusive, so one configure builds both from the same
# patched tree. PPSSPPHeadless is the default headless debugging path; PPSSPPSDL is the HITL
# `display:true` build (a real window a human sees and plays while the agent drives the same debugger
# WebSocket). Both carry the same loopback, state/capture and isolated-memstick patches,
# with upstream debugger-port handling, so the launcher can pick either binary with one build.
# Homebrew upgrades replace versioned Fontconfig Cellar paths. Drop only those cached discovery
# values before configuring so an existing build tree follows the currently linked formula instead
# of failing on a deleted older include directory.
# Both frontends include __FILE__ in diagnostic messages.
source_map="-ffile-prefix-map=$(cd "$SRC" && pwd -P)=ppsspp"
link_flags="${LDFLAGS:-}"
# The bundled FFmpeg archives carry object paths into the Mach-O debug map.
if [ "$(uname)" = Darwin ]; then link_flags="$link_flags -Wl,-S"; fi
cmake -S "$SRC" -B "$SRC/build-headless" -DHEADLESS=ON -DCMAKE_BUILD_TYPE=Release \
  "-DCMAKE_C_FLAGS:STRING=${CFLAGS:-} \"$source_map\"" \
  "-DCMAKE_CXX_FLAGS:STRING=${CXXFLAGS:-} \"$source_map\"" \
  "-DCMAKE_EXE_LINKER_FLAGS:STRING=$link_flags" \
  -U 'Fontconfig_*' -U '*FONTCONFIG*'
# PPSSPPHeadless is the guaranteed default target — a failure here fails the build (set -e).
cmake --build "$SRC/build-headless" --target PPSSPPHeadless -j "${PPSSPP_JOBS:-2}"
cmake "-DBINARY=$SRC/build-headless/PPSSPPHeadless" "-DUPSTREAM=$PPSSPP_REPO" \
  "-DCOMMIT=$PPSSPP_COMMIT" "-DPATCHSET=$ACTUAL_PATCHSET_SHA256" -P "$HERE/build-identity.cmake"
echo "built: $SRC/build-headless/PPSSPPHeadless"
# Linux needs SDL3 and SDL3_ttf for the GUI. macOS uses the pinned SDL3 framework.
# Release builds require the GUI. Local builds can use headless alone.
# Opt out entirely with EMUCAP_PPSSPP_BUILD_GUI=0.
if [ "${EMUCAP_PPSSPP_BUILD_GUI:-1}" != "0" ]; then
  if cmake --build "$SRC/build-headless" --target PPSSPPSDL -j "${PPSSPP_JOBS:-2}"; then
    target="$SRC/build-headless/PPSSPPSDL"
    if [ "$(uname)" = Darwin ]; then target="$target.app"; fi
    echo "built: $target (HITL display:true)"
  else
    if [ "${EMUCAP_PPSSPP_REQUIRE_GUI:-0}" = 1 ]; then
      echo "ERROR: required PPSSPPSDL target failed to build" >&2
      exit 1
    fi
    echo "WARNING: PPSSPPSDL (GUI/display:true) target failed to build — PPSSPPHeadless is ready for headless debugging." >&2
    if [ "$(uname)" = Linux ]; then
      echo "         For display:true, install SDL3 + SDL3_ttf using build-sdl.sh and re-run." >&2
    fi
  fi
else
  echo "skipped: PPSSPPSDL (EMUCAP_PPSSPP_BUILD_GUI=0) — headless only; display:true is unavailable until built"
fi

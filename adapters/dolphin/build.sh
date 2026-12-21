#!/usr/bin/env bash
# Build the pinned Dolphin fork used by the native GameCube/Wii adapter.
set -euo pipefail
if [ "${EMUCAP_DOLPHIN_REQUIRE_GUI:-0}" = 1 ] && [ "${EMUCAP_DOLPHIN_BUILD_GUI:-1}" = 0 ]; then
  echo "ERROR: GUI is required but disabled" >&2
  exit 1
fi

HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/../_common/build-lock.sh"
. "$HERE/upstream.lock"

patchset_sha256() (
  cd "$HERE"
  {
    shasum -a 256 EmuCap.cpp EmuCap.h EmuCapInput.cpp EmuCapInput.h EmuCapTemporal.h EmuCapPacing.h EmuCapAudio.h EmuCapOwner.h EmuCapWire.h EmuCapOwned.inl ../_common/emucap_front_auth.h
    for record_header in EmuCapPPCDispatch.h EmuCapPPCFrame.h EmuCapPPCWindow.inl EmuCapPPCSave.inl EmuCapRecordWindow.h EmuCapRecordSink.h; do
      if [ -f "$record_header" ]; then shasum -a 256 "$record_header"; fi
    done
    shasum -a 256 ../_common/emucap_instruction_block.h
    find patches -type f -name '*.patch' -print0 |
      LC_ALL=C sort -z |
      xargs -0 shasum -a 256
  } | shasum -a 256 | awk '{print $1}'
)
if [ "${1:-}" = "--print-patchset" ]; then
  patchset_sha256
  exit 0
fi

WORK_INPUT="${EMUCAP_DOLPHIN_WORK:-$HERE/work}"
[ ! -L "$WORK_INPUT" ] || {
  echo "ERROR: Dolphin work path must not be a symlink: $WORK_INPUT" >&2
  exit 1
}
mkdir -p "$WORK_INPUT"
WORK="$(cd "$WORK_INPUT" && pwd -P)"
emucap_acquire_build_lock "${EMUCAP_BUILD_LOCK:-$WORK/.build.lock}" "Dolphin"

SRC="$WORK/dolphin-src"
ORIGIN="${EMUCAP_DOLPHIN_SRC:-$DOLPHIN_REPO}"
if [ ! -d "$SRC/.git" ]; then
  # Fetch only the locked revision. Local shallow origins must not become partial-clone
  # promisors: nested lazy fetches can recurse while Git prepares the checkout.
  git init -q "$SRC"
  git -C "$SRC" remote add origin "$ORIGIN"
fi
git -C "$SRC" fetch --depth 1 origin "$DOLPHIN_COMMIT"
# A reused work tree contains the previous patch stack. Restore it against its
# current HEAD before changing revisions, then remove only files introduced by
# repository-owned patches or copied adapter sources. Build outputs remain.
if git -C "$SRC" rev-parse --verify HEAD >/dev/null 2>&1; then
  git -C "$SRC" checkout -- .
fi
while IFS= read -r -d '' patch; do
  while IFS= read -r added_file; do
    case "$added_file" in
      a/*|b/*|i/*|w/*) added_file="${added_file#*/}" ;;
    esac
    case "$added_file" in
      /*|../*|*/../*|*/..|.)
        echo "ERROR: patch adds a file outside the Dolphin source tree: $added_file" >&2
        exit 1
        ;;
      *) rm -f -- "$SRC/$added_file" ;;
    esac
  done < <(awk '/^--- \/dev\/null$/{getline; sub(/^\+\+\+ /, ""); print}' "$patch")
done < <(find "$HERE/patches" -type f -name '*.patch' -print0 | LC_ALL=C sort -z)
git -C "$SRC" clean -fdq -- \
  Source/Core/Core/EmuCap.cpp \
  Source/Core/Core/EmuCap.h \
  Source/Core/Core/EmuCapInput.cpp \
  Source/Core/Core/EmuCapInput.h \
  Source/Core/Core/EmuCapTemporal.h \
  Source/Core/Core/EmuCapOwner.h \
  Source/Core/Core/EmuCapWire.h \
  Source/Core/Core/EmuCapOwned.inl \
  Source/Core/Core/EmuCapPacing.h \
  Source/Core/Core/EmuCapAudio.h \
  Source/Core/Core/EmuCapFrontAuth.h Source/Core/Core/EmuCapPPCDispatch.h Source/Core/Core/EmuCapPPCFrame.h Source/Core/Core/EmuCapPPCWindow.inl Source/Core/Core/EmuCapPPCSave.inl Source/Core/Core/EmuCapRecordWindow.h Source/Core/Core/EmuCapRecordSink.h Source/Core/Core/EmuCapInstructionBlock.h
git -C "$SRC" checkout --detach "$DOLPHIN_COMMIT"

# These top-level submodules are Windows- or Android-only. Desktop Unix builds use the remaining
# pinned submodules plus any system libraries found by CMake.
git -C "$SRC" config -f .gitmodules --get-regexp path |
  awk '{print $2}' |
  while IFS= read -r module; do
    case "$module" in
      Externals/Qt|Externals/FFmpeg-bin|Externals/wil|Externals/libadrenotools) continue ;;
    esac
    printf '%s\n' "$module"
  done |
  xargs git -C "$SRC" submodule update --init --recursive --depth 1 --jobs "${EMUCAP_BUILD_JOBS:-8}" --

# The pre-switch checkout restored every tracked file, including all
# targets of newly added patches. Copied adapter files were cleaned above.
PATCHSET_SHA256="$(patchset_sha256)"
if [ "$DOLPHIN_PATCHSET_SHA256" != "pending" ] &&
   [ "$PATCHSET_SHA256" != "$DOLPHIN_PATCHSET_SHA256" ]; then
  echo "ERROR: patchset digest differs from upstream.lock" >&2
  exit 1
fi

cp "$HERE/EmuCap.cpp" "$SRC/Source/Core/Core/EmuCap.cpp"
cp "$HERE/EmuCap.h" "$SRC/Source/Core/Core/EmuCap.h"
cp "$HERE/EmuCapInput.cpp" "$SRC/Source/Core/Core/EmuCapInput.cpp"
cp "$HERE/EmuCapInput.h" "$SRC/Source/Core/Core/EmuCapInput.h"
cp "$HERE/EmuCapTemporal.h" "$SRC/Source/Core/Core/EmuCapTemporal.h"
cp "$HERE/EmuCapOwner.h" "$SRC/Source/Core/Core/EmuCapOwner.h"
cp "$HERE/EmuCapWire.h" "$SRC/Source/Core/Core/EmuCapWire.h"
cp "$HERE/EmuCapOwned.inl" "$SRC/Source/Core/Core/EmuCapOwned.inl"
cp "$HERE/EmuCapPacing.h" "$SRC/Source/Core/Core/EmuCapPacing.h"
cp "$HERE/EmuCapAudio.h" "$SRC/Source/Core/Core/EmuCapAudio.h"
for record_header in EmuCapPPCDispatch.h EmuCapPPCFrame.h EmuCapPPCWindow.inl EmuCapPPCSave.inl EmuCapRecordWindow.h EmuCapRecordSink.h; do
  if [ -f "$HERE/$record_header" ]; then cp "$HERE/$record_header" "$SRC/Source/Core/Core/$record_header"; fi
done
cp "$HERE/../_common/emucap_instruction_block.h" "$SRC/Source/Core/Core/EmuCapInstructionBlock.h"
cp "$HERE/../_common/emucap_front_auth.h" "$SRC/Source/Core/Core/EmuCapFrontAuth.h"
collect_patches() {
  local LC_ALL=C
  PATCHES=("$HERE"/patches/*.patch)
}
collect_patches
[ "${PATCHES[0]##*/}" = "0000-baseline.patch" ] && [ -s "${PATCHES[0]}" ] || {
  echo "ERROR: missing Dolphin baseline patch" >&2
  exit 1
}
for patch in "${PATCHES[@]}"; do
  echo "applying ${patch##*/}"
  git -C "$SRC" apply --check "$patch"
  git -C "$SRC" apply "$patch"
done

if [ "$(uname)" = "Darwin" ]; then
  export CC=/usr/bin/clang
  export CXX=/usr/bin/clang++
fi
bash "$HERE/test-settings.sh" "$SRC"
bash "$HERE/test-mixer.sh" "$SRC"
bash "$HERE/test-state-failure.sh" "$SRC"
JOBS="${EMUCAP_BUILD_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}"
# Keep __FILE__ diagnostics relative to the pinned source in both frontends.
source_map="-ffile-prefix-map=$(cd "$SRC" && pwd -P)=dolphin"
link_flags="${LDFLAGS:-}"
if [ "$(uname)" = Darwin ]; then link_flags="$link_flags -Wl,-S"; fi
COMMON_ARGS=(
  "-DCMAKE_C_FLAGS:STRING=${CFLAGS:-} \"$source_map\""
  "-DCMAKE_CXX_FLAGS:STRING=${CXXFLAGS:-} \"$source_map\""
  "-DCMAKE_EXE_LINKER_FLAGS:STRING=$link_flags"
  -G Ninja
  -DCMAKE_BUILD_TYPE=Release
  -DENABLE_VULKAN=OFF
  -DUSE_BUNDLED_MOLTENVK=OFF
  -DMACOS_CODE_SIGNING=OFF
  -DUSE_SYSTEM_LIBS=AUTO
  # The bundled fmt is pinned with the Dolphin commit instead of whichever host fmt is installed.
  -DUSE_SYSTEM_FMT=OFF
)
if [ "$(uname)" = Darwin ]; then
  # Dolphin enables separate Objective-C languages for the Metal and Cocoa
  # backends. CMake does not forward C/C++ flags to their .m and .mm files.
  COMMON_ARGS+=(
    "-DCMAKE_OBJC_FLAGS:STRING=${OBJCFLAGS:-} \"$source_map\""
    "-DCMAKE_OBJCXX_FLAGS:STRING=${OBJCXXFLAGS:-} \"$source_map\""
  )
fi

# Cached system-library paths go stale when the host package manager upgrades them, so each build
# configures from a fresh cache. Unchanged compile commands keep their objects.
HEADLESS_BUILD="$SRC/build-emucap-headless"
rm -f "$HEADLESS_BUILD/CMakeCache.txt"
cmake -S "$SRC" -B "$HEADLESS_BUILD" "${COMMON_ARGS[@]}" -DENABLE_HEADLESS=ON -DENABLE_NOGUI=ON -DENABLE_QT=OFF
cmake --build "$HEADLESS_BUILD" --target dolphin-nogui -j "$JOBS"

write_metadata() {
  destination="$1"
  binary="$2"
  sys="$3"
  digest_file="$(mktemp)"
  cmake "-DROOT=$sys" "-DOUTPUT=$digest_file" -P "$HERE/hash-sys.cmake"
  sys_digest="$(cat "$digest_file")"
  rm -f -- "$digest_file"
  mkdir -p "$(dirname "$destination")"
  {
    printf '{\n'
    printf '  "upstream": "%s",\n' "$DOLPHIN_REPO"
    printf '  "commit": "%s",\n' "$DOLPHIN_COMMIT"
    printf '  "host_api": %s,\n' "$DOLPHIN_HOST_API"
    printf '  "binary_sha256": "%s",\n' "$(shasum -a 256 -b "$binary" | awk '{print $1}')"
    printf '  "sys_manifest_sha256": "%s",\n' "$sys_digest"
    printf '  "patchset_sha256": "%s"\n' "$PATCHSET_SHA256"
    printf '}\n'
  } >"$destination"
}

# Standalone Linux executables discover immutable system assets beside the binary.
# Stage those assets for the portable launcher and release packager, without user data.
stage_system_data() {
  destination="$1"
  rm -rf "$destination/Sys"
  cmake -E copy_directory "$SRC/Data/Sys" "$destination/Sys"
}

stage_system_data "$HEADLESS_BUILD/Binaries"
HEADLESS_BIN="$HEADLESS_BUILD/Binaries/dolphin-emu-nogui"
write_metadata "$HEADLESS_BUILD/Binaries/emucap-dolphin-build.json" "$HEADLESS_BIN" "$HEADLESS_BUILD/Binaries/Sys"
echo "built: $HEADLESS_BIN"

# A GUI build is optional so a headless build host remains useful. On macOS, install Qt 6 and leave
# EMUCAP_DOLPHIN_BUILD_GUI at its default to produce DolphinQt.app for display=true.
if [ "${EMUCAP_DOLPHIN_BUILD_GUI:-1}" != "0" ]; then
  GUI_BUILD="$SRC/build-emucap-gui"
  rm -f "$GUI_BUILD/CMakeCache.txt"
  if cmake -S "$SRC" -B "$GUI_BUILD" "${COMMON_ARGS[@]}" -DENABLE_HEADLESS=OFF -DENABLE_QT=ON &&
     cmake --build "$GUI_BUILD" --target dolphin-emu -j "$JOBS"; then
    if [ -d "$GUI_BUILD/Binaries/DolphinQt.app" ]; then
      app="$GUI_BUILD/Binaries/DolphinQt.app"
      rm -f -- "$app/Contents/MacOS/emucap-dolphin-build.json"
      write_metadata "$GUI_BUILD/Binaries/emucap-dolphin-build.json" "$app/Contents/MacOS/DolphinQt" "$app/Contents/Resources/Sys"
      echo "built: $GUI_BUILD/Binaries/DolphinQt.app"
    else
      stage_system_data "$GUI_BUILD/Binaries"
      write_metadata "$GUI_BUILD/Binaries/emucap-dolphin-build.json" "$GUI_BUILD/Binaries/dolphin-emu" "$GUI_BUILD/Binaries/Sys"
      echo "built: $GUI_BUILD/Binaries"
    fi
  else
    if [ "${EMUCAP_DOLPHIN_REQUIRE_GUI:-0}" = 1 ]; then
      echo "ERROR: required Dolphin GUI target failed to build" >&2
      exit 1
    fi
    echo "WARNING: Dolphin GUI build failed; the headless build is ready." >&2
  fi
fi

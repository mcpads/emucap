#!/usr/bin/env bash
# Build the patched pinned PCSX2 upstream used by the PlayStation 2 PINE adapter.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
. "$HERE/../_common/build-lock.sh"
. "$HERE/upstream.lock"

PATCHSET_SHA256="$(
  cd "$HERE"
  find patches -type f -name '*.patch' -print0 |
    LC_ALL=C sort -z |
    while IFS= read -r -d '' source_patch; do
      digest="$(shasum -a 256 -b "$source_patch" | awk '{print $1}')"
      printf '%s  %s\n' "$digest" "$source_patch"
    done |
    shasum -a 256 -b |
    awk '{print $1}'
)"
if [ "$PCSX2_PATCHSET_SHA256" != "pending" ] &&
   [ "$PATCHSET_SHA256" != "$PCSX2_PATCHSET_SHA256" ]; then
  echo "ERROR: patchset digest differs from upstream.lock: expected=$PCSX2_PATCHSET_SHA256 actual=$PATCHSET_SHA256" >&2
  exit 1
fi

WORK_INPUT="${EMUCAP_PCSX2_WORK:-$HERE/work}"
[ ! -L "$WORK_INPUT" ] || {
  echo "ERROR: PCSX2 work path must not be a symlink: $WORK_INPUT" >&2
  exit 1
}
mkdir -p "$WORK_INPUT"
WORK="$(cd "$WORK_INPUT" && pwd -P)"
emucap_acquire_build_lock "${EMUCAP_BUILD_LOCK:-$WORK/.build.lock}" "PCSX2"

SRC="$WORK/pcsx2"
ORIGIN="${EMUCAP_PCSX2_SRC:-$PCSX2_REPO}"
if [ ! -d "$SRC/.git" ]; then
  # Fetch the locked revision without making local shallow origins partial-clone promisors.
  git init -q "$SRC"
  git -C "$SRC" remote add origin "$ORIGIN"
fi
if ! git -C "$SRC" cat-file -e "$PCSX2_COMMIT^{commit}" 2>/dev/null; then
  git -C "$SRC" fetch --depth 1 origin "$PCSX2_COMMIT"
fi
# A reused work tree still contains the previous locked patch stack. Restore that
# stack against its own HEAD before switching revisions, then remove every file
# introduced by the current locked patches. Build outputs remain untouched.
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
        echo "ERROR: patch adds a file outside the PCSX2 source tree: $added_file" >&2
        exit 1
        ;;
      *) rm -f -- "$SRC/$added_file" ;;
    esac
  done < <(awk '/^--- \/dev\/null$/{getline; sub(/^\+\+\+ /, ""); print}' "$patch")
done < <(find "$HERE/patches" -type f -name '*.patch' -print0 | LC_ALL=C sort -z)
git -C "$SRC" checkout --detach "$PCSX2_COMMIT"
git -C "$SRC" checkout -- \
  .github/workflows/scripts/windows/build-dependencies.bat \
  common/FileSystem.cpp \
  cmake/BuildParameters.cmake \
  pcsx2/DebugTools/Breakpoints.cpp \
  pcsx2/DebugTools/Breakpoints.h \
  pcsx2/GS/GS.cpp \
  pcsx2/GS/GS.h \
  pcsx2/GS/GSState.cpp \
  pcsx2/GS/GSState.h \
  pcsx2/GS/Renderers/Common/GSDevice.cpp \
  pcsx2/GS/Renderers/Common/GSDevice.h \
  pcsx2/GS/Renderers/Common/GSRenderer.cpp \
  pcsx2/GS/Renderers/Common/GSRenderer.h \
  pcsx2/GS/Renderers/DX12/D3D12ShaderCache.h \
  pcsx2/GS/Renderers/HW/GSRendererHW.cpp \
  pcsx2/GS/Renderers/HW/GSTextureCache.cpp \
  pcsx2/GS/Renderers/HW/GSTextureCache.h \
  pcsx2/Interpreter.cpp \
  pcsx2/R5900.cpp \
  pcsx2/MTGS.cpp \
  pcsx2/MTGS.h \
  pcsx2/PINE.cpp \
  pcsx2/PINE.h \
  pcsx2/Pcsx2Config.cpp \
  pcsx2/SIO/Pad/Pad.cpp \
  pcsx2/SIO/Pad/Pad.h \
  pcsx2/SIO/Sio.cpp \
  pcsx2/SIO/Sio.h \
  pcsx2/SaveState.cpp \
  pcsx2/VMManager.cpp \
  pcsx2/VMManager.h \
  pcsx2/x86/ix86-32/iR5900.cpp \
  tests/ctest/common/filesystem_tests.cpp
for patch in "$HERE"/patches/*.patch; do
  echo "applying $(basename "$patch")"
  git -C "$SRC" apply --check "$patch"
  git -C "$SRC" apply "$patch"
done
git -C "$SRC" diff --check

BLOCK_HEADER="$HERE/../_common/emucap_instruction_block.h"
[ "$(shasum -a 256 "$BLOCK_HEADER" | awk '{print $1}')" = "$PCSX2_INSTRUCTION_BLOCK_HEADER_SHA256" ] || {
  echo "ERROR: EE instruction block header differs from upstream.lock" >&2
  exit 1
}
cp "$BLOCK_HEADER" "$SRC/pcsx2/emucap_instruction_block.h"

PATCHES_SRC="$WORK/pcsx2-patches"
if [ ! -d "$PATCHES_SRC/.git" ]; then
  git clone --filter=blob:none --no-checkout "$PCSX2_PATCHES_REPO" "$PATCHES_SRC"
fi
if ! git -C "$PATCHES_SRC" cat-file -e "$PCSX2_PATCHES_COMMIT^{commit}" 2>/dev/null; then
  git -C "$PATCHES_SRC" fetch --depth 1 origin "$PCSX2_PATCHES_COMMIT"
fi
git -C "$PATCHES_SRC" checkout --detach "$PCSX2_PATCHES_COMMIT"
PATCHES_TREE="$(git -C "$PATCHES_SRC" rev-parse "$PCSX2_PATCHES_COMMIT:patches")"
[ "$PATCHES_TREE" = "$PCSX2_PATCHES_TREE" ] || {
  echo "ERROR: PCSX2 patches tree differs from upstream.lock" >&2
  exit 1
}
PATCHES_ARCHIVE="$SRC/bin/resources/patches.zip"
PATCHES_MTIME="$(git -C "$PATCHES_SRC" show -s --format=%cI "$PCSX2_PATCHES_COMMIT")"
# Store entries without compressor-version differences and force LF/UTC metadata.
TZ=UTC git -c core.autocrlf=false -c core.eol=lf -C "$PATCHES_SRC" archive \
  --format=zip -0 \
  --mtime="$PATCHES_MTIME" \
  "$PCSX2_PATCHES_COMMIT:patches" \
  >"$PATCHES_ARCHIVE.tmp"
PATCHES_ARCHIVE_SHA256="$(shasum -a 256 -b "$PATCHES_ARCHIVE.tmp" | awk '{print $1}')"
[ "$PATCHES_ARCHIVE_SHA256" = "$PCSX2_PATCHES_ARCHIVE_SHA256" ] || {
  echo "ERROR: generated PCSX2 patches archive differs from upstream.lock: expected=$PCSX2_PATCHES_ARCHIVE_SHA256 actual=$PATCHES_ARCHIVE_SHA256" >&2
  exit 1
}
mv "$PATCHES_ARCHIVE.tmp" "$PATCHES_ARCHIVE"

JOBS="${EMUCAP_BUILD_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}"
BUILD="$SRC/build-emucap"
COMMON_ARGS=(
  -G Ninja
  -DCMAKE_BUILD_TYPE=Release
  -DENABLE_TESTS=OFF
  -DCMAKE_DISABLE_PRECOMPILE_HEADERS=ON
)

if [ "$(uname)" = "Darwin" ]; then
  if ! xcrun metal --version >/dev/null 2>&1; then
    echo "ERROR: Xcode's Metal Toolchain is required; run: xcodebuild -downloadComponent MetalToolchain" >&2
    exit 1
  fi
  # PCSX2 recommends an x86_64 build on Apple Silicon. Do not let shell-wide Homebrew flags
  # redirect the official dependency build to incompatible arm64 headers or libraries.
  unset CFLAGS CXXFLAGS CPPFLAGS LDFLAGS PKG_CONFIG_PATH PKG_CONFIG_LIBDIR
  export CC=/usr/bin/clang
  export CXX=/usr/bin/clang++
  # Xcode 27 no longer accepts an 11.0 deployment target. Keep the dependency
  # graph and the emulator bundle on one explicit target, and include it in the
  # cache identity so a portable build can select another supported target.
  PCSX2_MACOS_DEPLOYMENT_TARGET="${EMUCAP_PCSX2_MACOS_DEPLOYMENT_TARGET:-12.0}"
  DEPS="${EMUCAP_PCSX2_DEPS:-$WORK/deps-macos-x64}"
  DEPS_SCRIPT="$SRC/.github/workflows/scripts/macos/build-dependencies.sh"
  DEPS_SCRIPT_SHA256="$(shasum -a 256 -b "$DEPS_SCRIPT" "$HERE/build-dependencies.sh" | awk '{print $1}' | tr -d '\n')"
  DEPS_KEY="$PCSX2_COMMIT:$DEPS_SCRIPT_SHA256:$PCSX2_MACOS_DEPLOYMENT_TARGET"
  DEPS_STAMP="$DEPS/.emucap-pcsx2-dependencies"
  if [ ! -f "$DEPS/lib/cmake/Qt6/Qt6Config.cmake" ] ||
     [ ! -f "$DEPS_STAMP" ] ||
     [ "$(cat "$DEPS_STAMP" 2>/dev/null || true)" != "$DEPS_KEY" ]; then
    echo "building PCSX2's pinned x86_64 macOS dependencies"
    (
      cd "$WORK"
      MACOSX_DEPLOYMENT_TARGET="$PCSX2_MACOS_DEPLOYMENT_TARGET" \
        BUILD_FFMPEG="${EMUCAP_PCSX2_BUILD_FFMPEG:-1}" bash "$HERE/build-dependencies.sh" "$DEPS_SCRIPT" "$DEPS"
    )
    printf '%s\n' "$DEPS_KEY" >"$DEPS_STAMP.tmp"
    mv "$DEPS_STAMP.tmp" "$DEPS_STAMP"
  fi
  LINK_FFMPEG=OFF
  if [ -e "$DEPS/lib/libavcodec.dylib" ] &&
     lipo -archs "$DEPS/lib/libavcodec.dylib" 2>/dev/null | grep -qw x86_64; then
    LINK_FFMPEG=ON
  else
    COMMON_ARGS+=(-DCMAKE_DISABLE_FIND_PACKAGE_FFMPEG=TRUE)
  fi
  COMMON_ARGS+=(
    -DCMAKE_PREFIX_PATH="$DEPS"
    -DCMAKE_OSX_DEPLOYMENT_TARGET="$PCSX2_MACOS_DEPLOYMENT_TARGET"
    -DCMAKE_OSX_ARCHITECTURES=x86_64
    -DCMAKE_APPLE_SILICON_PROCESSOR=x86_64
    -DDISABLE_ADVANCE_SIMD=ON
    -DUSE_LINKED_FFMPEG="$LINK_FFMPEG"
  )
fi

case "$(uname -s)" in
  MINGW*|MSYS*)
    powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass \
      -File "$(cygpath -w "$HERE/build-windows.ps1")" \
      -Source "$(cygpath -w "$SRC")" -Build "$(cygpath -w "$BUILD")" \
      -MsysRoot "$(cygpath -w /)" -Jobs "$JOBS"
    ;;
  *)
    # Clang embeds locations from inline Qt and ryml headers in both diagnostics
    # and debug information. Linux builds these outside the emulator work tree.
    maps="\"-ffile-prefix-map=$WORK=pcsx2\""
    deps_root="$ROOT/native-dependencies/pcsx2"
    if [ "$(uname -s)" = Darwin ]; then deps_root="$DEPS"; fi
    if [ -d "$deps_root" ]; then
      maps+=" \"-ffile-prefix-map=$(cd "$deps_root" && pwd -P)=pcsx2-deps\""
    fi
    cmake -S "$SRC" -B "$BUILD" "${COMMON_ARGS[@]}" \
      "-DCMAKE_C_FLAGS=${CFLAGS:+$CFLAGS }$maps" "-DCMAKE_CXX_FLAGS=${CXXFLAGS:+$CXXFLAGS }$maps"
    cmake --build "$BUILD" --target pcsx2-qt -j "$JOBS"
    ;;
esac
cargo build --manifest-path "$ROOT/Cargo.toml" --release --bin emucap-pcsx2-bridge

PCSX2_BIN=
for candidate in \
  "$BUILD/pcsx2-qt/PCSX2.app/Contents/MacOS/PCSX2" \
  "$BUILD/pcsx2-qt/pcsx2-qt.app/Contents/MacOS/pcsx2-qt" \
  "$BUILD/pcsx2-qt/PCSX2-Qt.app/Contents/MacOS/PCSX2-Qt" \
  "$BUILD/pcsx2-qt/pcsx2-qt" \
  "$BUILD/bin/pcsx2-qt" \
  "$BUILD/bin/pcsx2-qt.exe"; do
  if [ -f "$candidate" ]; then
    PCSX2_BIN="$candidate"
    break
  fi
done
[ -n "$PCSX2_BIN" ] || {
  echo "ERROR: PCSX2 executable was not found below $BUILD" >&2
  exit 1
}

if [[ "$PCSX2_BIN" == *.app/Contents/MacOS/* ]]; then
  PACKAGED_PATCHES="$(dirname "$(dirname "$PCSX2_BIN")")/Resources/patches.zip"
else
  PACKAGED_PATCHES="$(dirname "$PCSX2_BIN")/resources/patches.zip"
fi
[ -s "$PACKAGED_PATCHES" ] || {
  echo "ERROR: built-in game patches were not packaged at $PACKAGED_PATCHES" >&2
  exit 1
}
PACKAGED_PATCHES_SHA256="$(shasum -a 256 "$PACKAGED_PATCHES" | awk '{print $1}')"
[ "$PACKAGED_PATCHES_SHA256" = "$PCSX2_PATCHES_ARCHIVE_SHA256" ] || {
  echo "ERROR: packaged built-in game patches differ from upstream.lock" >&2
  exit 1
}

METADATA="$(dirname "$PCSX2_BIN")/emucap-pcsx2-build.json"
if [ "$(uname)" = "Darwin" ] && [[ "$PCSX2_BIN" == *.app/Contents/MacOS/* ]]; then
  PCSX2_APP="$(dirname "$(dirname "$(dirname "$PCSX2_BIN")")")"
  METADATA="$(dirname "$PCSX2_APP")/emucap-pcsx2-build.json"
  # Relinking restores dependency-prefix paths. Replace bundled libraries too:
  # macdeployqt otherwise retains older files already present in the bundle.
  rm -f -- "$METADATA" "$(dirname "$PCSX2_BIN")/emucap-pcsx2-build.json"
  "$DEPS/bin/macdeployqt" "$PCSX2_APP" -no-strip -always-overwrite
fi

if [ "$(uname)" = "Darwin" ] && [[ "$PCSX2_BIN" == *.app/Contents/MacOS/* ]]; then
  codesign \
    --force \
    --deep \
    --sign - \
    --entitlements "$SRC/pcsx2/Resources/PCSX2.entitlements" \
    "$PCSX2_APP"
  codesign --verify --deep --strict "$PCSX2_APP"
fi

# The final executable includes its code signature; store its digest outside the sealed bundle.
{
  printf '{\n'
  printf '  "upstream": "%s",\n' "$PCSX2_REPO"
  printf '  "commit": "%s",\n' "$PCSX2_COMMIT"
  printf '  "patches_upstream": "%s",\n' "$PCSX2_PATCHES_REPO"
  printf '  "patches_commit": "%s",\n' "$PCSX2_PATCHES_COMMIT"
  printf '  "patches_tree": "%s",\n' "$PCSX2_PATCHES_TREE"
  printf '  "patches_archive_sha256": "%s",\n' "$PCSX2_PATCHES_ARCHIVE_SHA256"
  printf '  "binary_sha256": "%s",\n' "$(shasum -a 256 -b "$PCSX2_BIN" | awk '{print $1}')"
  printf '  "host_api": %s,\n' "$PCSX2_HOST_API"
  printf '  "patchset_sha256": "%s"\n' "$PATCHSET_SHA256"
  printf '}\n'
} >"$METADATA"



echo "built: $PCSX2_BIN"
echo "bridge: $ROOT/target/release/emucap-pcsx2-bridge"
echo "set EMUCAP_PCSX2_BIOS to an absolute path before launch"

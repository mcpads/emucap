#!/usr/bin/env bash
# Build the pinned debugger-enabled Mupen64Plus bundle used by the N64 adapter.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/../_common/build-lock.sh"
. "$HERE/upstream.lock"

DEFAULT_WORK="$HERE/work"
WORK_INPUT="${EMUCAP_M64P_WORK:-$DEFAULT_WORK}"
CUSTOM_WORK=0
if [ -n "${EMUCAP_M64P_WORK:-}" ]; then
  CUSTOM_WORK=1
fi
[ ! -L "$WORK_INPUT" ] || {
  echo "ERROR: Mupen64Plus work path must not be a symlink: $WORK_INPUT" >&2
  exit 1
}
WORK_CREATED=0
if [ ! -d "$WORK_INPUT" ]; then
  WORK_CREATED=1
fi
mkdir -p "$WORK_INPUT"
WORK="$(cd "$WORK_INPUT" && pwd -P)"
OWNER_FILE="$WORK/.emucap-mupen64plus-work"
work_has_entries() {
  [ -n "$(find "$WORK" -mindepth 1 -maxdepth 1 -print -quit)" ]
}
if [ "$CUSTOM_WORK" = "1" ] && [ ! -f "$OWNER_FILE" ]; then
  if [ "$WORK_CREATED" != "1" ] && work_has_entries; then
    echo "ERROR: EMUCAP_M64P_WORK is not empty or emucap-owned: $WORK" >&2
    echo "       Use an empty build directory or one previously created by this script." >&2
    exit 2
  fi
fi
emucap_acquire_build_lock "${EMUCAP_BUILD_LOCK:-$WORK/.build.lock}" "Mupen64Plus"
: >"$OWNER_FILE"

sha256_path() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    echo "ERROR: shasum or sha256sum is required" >&2
    return 1
  fi
}

ARCHIVE="$WORK/mupen64plus-bundle-src-$M64P_VERSION.tar.gz"
if [ ! -f "$ARCHIVE" ]; then
  curl -fL "$M64P_BUNDLE_URL" -o "$ARCHIVE.part"
  mv "$ARCHIVE.part" "$ARCHIVE"
fi
ACTUAL_SHA="$(sha256_path "$ARCHIVE")"
if [ "$ACTUAL_SHA" != "$M64P_BUNDLE_SHA256" ]; then
  echo "ERROR: Mupen64Plus archive digest mismatch: $ACTUAL_SHA" >&2
  exit 1
fi

SRC="$WORK/mupen64plus-bundle-src-$M64P_VERSION"
if [ ! -d "$SRC" ]; then
  tar -xzf "$ARCHIVE" -C "$WORK"
fi
[ -f "$SRC/m64p_build.sh" ] || {
  echo "ERROR: incomplete Mupen64Plus source tree: $SRC" >&2
  exit 1
}

RICE_PATCH="$HERE/patches/0025-skip-empty-rice-texture-rows.patch"
MEMPAK_PATCH="$HERE/patches/0026-use-netplay-seed-for-new-recording-controller-paks.patch"
PATCHES=(
  "$HERE/patches/0001-fail-closed-core-worker-init.patch"
  "$HERE/patches/0002-consume-breakpoint-latch.patch"
  "$HERE/patches/0003-slice-speed-limiter-wait.patch"
  "$HERE/patches/0004-reanchor-limiter-after-pause.patch"
  "$HERE/patches/0005-preserve-interrupt-jitter-state.patch"
  "$HERE/patches/0006-frame-resume-pacing-hook.patch"
  "$HERE/patches/0007-prepare-native-state-load-before-resume.patch"
  "$HERE/patches/0008-native-pacing-transaction.patch"
  "$HERE/patches/0009-pure-rdram-observation.patch"
  "$HERE/patches/0010-use-standard-debugger-integer-types.patch"
  "$HERE/patches/0011-link-mingw-binutils-dependencies.patch"
  "$HERE/patches/0012-controller-input-override.patch"
  "$HERE/patches/0013-controller-poll-boundary.patch"
  "$HERE/patches/0014-hidden-renderer.patch"
  "$HERE/patches/0015-state-job-boundary.patch"
  "$HERE/patches/0016-sample-pure-interpreter-dispatch.patch"
  "$HERE/patches/0017-replay-port-zero-controller-read.patch"
  "$HERE/patches/0018-record-pure-r4300-dispatch.patch"
  "$HERE/patches/0019-arm-trace-at-native-state-restore.patch"
  "$HERE/patches/0020-observe-completed-pi-rom-copies.patch"
  "$HERE/patches/0021-arm-at-cold-pif-hle-entry.patch"
  "$HERE/patches/0022-encode-bounded-r4300-instruction-blocks.patch"
  "$HERE/patches/0023-sample-r4300-while-rsp-task-is-serviced.patch"
  "$HERE/patches/0024-seal-dispatch-at-selected-vertical-interrupt.patch"
  "$RICE_PATCH"
  "$MEMPAK_PATCH"
)
if command -v shasum >/dev/null 2>&1; then
  ACTUAL_PATCHSET_SHA256="$(for source_patch in "${PATCHES[@]}"; do cat "$source_patch"; done | shasum -a 256 | awk '{print $1}')"
else
  ACTUAL_PATCHSET_SHA256="$(for source_patch in "${PATCHES[@]}"; do cat "$source_patch"; done | sha256sum | awk '{print $1}')"
fi
if [ "$ACTUAL_PATCHSET_SHA256" != "$M64P_PATCHSET_SHA256" ]; then
  echo "ERROR: Mupen64Plus patch stack does not match upstream.lock" >&2
  echo "  expected=$M64P_PATCHSET_SHA256" >&2
  echo "  actual=$ACTUAL_PATCHSET_SHA256" >&2
  exit 1
fi

# Restore every locally patched source from the verified archive before applying the patch stack.
# This prevents an ignored generated tree from silently contributing hand edits to a signed build.
PATCHED_MEMBERS=(
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-video-rice/src/RDP_Texture.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/rcp/rsp/rsp_core.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/api/vidext_sdl2_compat.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/backends/plugins_compat/plugins_compat.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/cart/cart_rom.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/controllers/game_controller.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/backends/plugins_compat/input_plugin_compat.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/projects/unix/Makefile"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/debugger/dbg_decoder.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/r4300/r4300_core.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/r4300/r4300_core.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/r4300/interrupt.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/r4300/pure_interp.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/r4300/cp0.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/device/r4300/cp0.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/api/frontend.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/api/api_export.ver"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/api/debugger.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/api/m64p_debugger.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/main/main.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/main/netplay.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/main/main.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/debugger/dbg_debugger.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/main/savestates.c"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/main/savestates.h"
  "mupen64plus-bundle-src-$M64P_VERSION/source/mupen64plus-core/src/main/workqueue.c"
)
# Added headers are not archive members; recreate them from the maintained patches.
rm -f "$SRC/source/mupen64plus-core/src/device/r4300/interrupt_jitter.h"
rm -f "$SRC/source/mupen64plus-core/src/api/m64p_emucap_pacing.h"
rm -f "$SRC/source/mupen64plus-core/src/api/emucap_dispatch.h" "$SRC/source/mupen64plus-core/src/api/emucap_dispatch.inc"
rm -f "$SRC/source/mupen64plus-core/src/api/emucap_trace_blocks.cpp"
tar -xzf "$ARCHIVE" -C "$WORK" "${PATCHED_MEMBERS[@]}"
CORE_SRC="$SRC/source/mupen64plus-core"
EIB_HEADER="$HERE/../_common/emucap_instruction_block.h"
[ "$(sha256_path "$EIB_HEADER")" = "$M64P_EIB_HEADER_SHA256" ] || { echo "incorrect EIB1 header digest" >&2; exit 1; }
cp "$EIB_HEADER" "$CORE_SRC/src/api/emucap_instruction_block.h"
for source_patch in "${PATCHES[@]}"; do
  echo "applying $(basename "$source_patch")"
  patch_root="$CORE_SRC"
  if [ "$source_patch" = "$RICE_PATCH" ]; then
    patch_root="$SRC/source/mupen64plus-video-rice"
  fi
  patch -d "$patch_root" -p1 --forward <"$source_patch"
done

if [ "$(uname)" = "Darwin" ]; then
  if ! command -v brew >/dev/null 2>&1; then
    echo "ERROR: debugger-enabled Mupen64Plus on macOS requires Homebrew binutils" >&2
    exit 1
  fi
  BINUTILS_PREFIX="$(brew --prefix binutils 2>/dev/null || true)"
  if [ ! -f "$BINUTILS_PREFIX/lib/libopcodes.a" ] || [ ! -f "$BINUTILS_PREFIX/include/dis-asm.h" ]; then
    echo "ERROR: install Homebrew binutils before building debugger-enabled Mupen64Plus" >&2
    exit 1
  fi
  export CPPFLAGS="-I$BINUTILS_PREFIX/include ${CPPFLAGS:-}"
  export LDFLAGS="-L$BINUTILS_PREFIX/lib ${LDFLAGS:-}"
  M64P_STRINGS="$BINUTILS_PREFIX/bin/strings"

  UI_PATCH="$WORK/mupen64plus-ui-console-macos.patch"
  if [ ! -f "$UI_PATCH" ]; then
    curl -fL "$M64P_MACOS_UI_PATCH_URL" -o "$UI_PATCH.part"
    mv "$UI_PATCH.part" "$UI_PATCH"
  fi
  PATCH_SHA="$(sha256_path "$UI_PATCH")"
  if [ "$PATCH_SHA" != "$M64P_MACOS_UI_PATCH_SHA256" ]; then
    echo "ERROR: Mupen64Plus macOS UI patch digest mismatch: $PATCH_SHA" >&2
    exit 1
  fi
  UI_SRC="$SRC/source/mupen64plus-ui-console"
  if patch -d "$UI_SRC" -p1 --forward --dry-run <"$UI_PATCH" >/dev/null 2>&1; then
    patch -d "$UI_SRC" -p1 --forward <"$UI_PATCH"
  elif ! patch -d "$UI_SRC" -p1 --reverse --dry-run <"$UI_PATCH" >/dev/null 2>&1; then
    echo "ERROR: Mupen64Plus macOS UI patch is neither applicable nor already applied" >&2
    exit 1
  fi
fi

JOBS="${EMUCAP_BUILD_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}"
(
  cd "$SRC"
  # The bundle script already installs to test/ via DESTDIR. Its UI compiles
  # PREFIX into the default core and plugin search paths.
  unset PREFIX LIBDIR COREDIR PLUGINDIR SHAREDIR
  # Keep generated dependency lists with host header paths out of source archives.
  M64P_COMPONENTS="core rom ui-console audio-sdl input-sdl rsp-hle video-rice" \
    ./m64p_build.sh \
      OBJDIR=.deps/emucap \
      DEBUGGER=1 \
      NO_SPEEX=1 \
      NO_SRC=1 \
      STRINGS="${M64P_STRINGS:-strings}" \
      INSTALL_STRIP_FLAG= \
      -j "$JOBS"
)

CORE="$SRC/test/libmupen64plus.dylib"
case "$(uname -s)" in
  MINGW*|MSYS*) CORE="$SRC/test/mupen64plus.dll" ;;
esac
if [ ! -f "$CORE" ]; then
  CORE="$SRC/test/libmupen64plus.so.2"
fi
[ -f "$CORE" ] || {
  echo "ERROR: debugger core library was not produced" >&2
  exit 1
}

# The Windows host loads the core and plugins with the safe DLL search flags. Those flags
# intentionally ignore PATH, so a MinGW build must carry its non-system runtime DLLs beside the
# native modules. `ldd` reports the transitive closure for the executable, core, and plugins; keep
# only dependencies owned by the active MinGW toolchain.
case "$(uname -s)" in
  MINGW*)
    MINGW_RUNTIME_INPUTS=("$CORE" "$SRC/test/mupen64plus.exe")
    for native_module in "$SRC/test"/mupen64plus-*.dll; do
      [ -f "$native_module" ] && MINGW_RUNTIME_INPUTS+=("$native_module")
    done
    while IFS= read -r runtime_dll; do
      [ -n "$runtime_dll" ] || continue
      cp -f "$runtime_dll" "$SRC/test/$(basename "$runtime_dll")"
    done < <(
      for native_module in "${MINGW_RUNTIME_INPUTS[@]}"; do
        ldd "$native_module"
      done | awk '$2 == "=>" && $3 ~ /^\/mingw[^/]*\/bin\/.*\.dll$/ { print $3 }' | sort -u
    )
    ;;
esac

case "$(uname -s)" in
  Darwin) CORE_SYMBOLS="$(nm -gU "$CORE")" ;;
  MINGW*|MSYS*) CORE_SYMBOLS="$(nm -g "$CORE")" ;;
  *) CORE_SYMBOLS="$(nm -D "$CORE")" ;;
esac
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]DebugSetCallbacks$' >/dev/null
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]DebugStep$' >/dev/null
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]DebugBreakpointConsume$' >/dev/null
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]DebugDecodeOp$' >/dev/null
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]CoreEmucapPacing$' >/dev/null
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]CoreEmucapInput$' >/dev/null
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]CoreEmucapSetPollCallback$' >/dev/null
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]CoreEmucapSetStateBoundaryCallback$' >/dev/null
printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]DebugMemReadRdram$' >/dev/null

for export in Version Position Start Finish Part Clear Restored RestoredRow; do
  printf '%s\n' "$CORE_SYMBOLS" | grep "[ _]DebugEmucapTrace${export}$" >/dev/null
done

printf '%s\n' "$CORE_SYMBOLS" | grep '[ _]DebugEmucapRspTaskContext$' >/dev/null

for export in Enable Position Read; do
  printf '%s\n' "$CORE_SYMBOLS" | grep "[ _]DebugEmucapPiDma${export}$" >/dev/null
done

ROM="$SRC/test/m64p_test_rom.v64"
ROM_SHA="$(sha256_path "$ROM")"
[ "$ROM_SHA" = "$M64P_TEST_ROM_SHA256" ] || {
  echo "ERROR: official N64 test ROM digest mismatch: $ROM_SHA" >&2
  exit 1
}

python3 - "$CORE" "$SRC/test" "$M64P_BUNDLE_URL" "$M64P_VERSION" "$M64P_CORE_COMMIT" "$M64P_HOST_API" \
  "$M64P_BUNDLE_SHA256" "$M64P_PATCHSET_SHA256" "$ROM_SHA" <<'PYMETA'
import hashlib, json, os, pathlib, sys, tempfile
core, directory, upstream, version, commit, api, bundle, patchset, test_rom = sys.argv[1:]
core = pathlib.Path(core)
directory = pathlib.Path(directory)
extension = ".dylib" if core.suffix == ".dylib" else ".dll" if core.suffix == ".dll" else ".so"
def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for data in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(data)
    return h.hexdigest()
plugins = ("mupen64plus-video-rice", "mupen64plus-input-sdl", "mupen64plus-rsp-hle")
assets = ("mupen64plus.ini", "InputAutoCfg.ini", "RiceVideoLinux.ini", "font.ttf", "mupencheat.txt")
metadata = dict(upstream=upstream, version=version, core_commit=commit, host_api=int(api),
                bundle_sha256=bundle, patchset_sha256=patchset, test_rom_sha256=test_rom,
                core_sha256=digest(core), plugin_sha256={k:digest(directory / (k + extension)) for k in plugins},
                data_sha256={k:digest(directory / k) for k in assets}, debugger=True)
with tempfile.NamedTemporaryFile("w", encoding="utf-8", dir=directory, delete=False) as dest:
    json.dump(metadata, dest, indent=2)
    dest.write("\n")
os.replace(dest.name, directory / "emucap-mupen64plus-build.json")
PYMETA

echo "built: $SRC/test/mupen64plus"
echo "core: $CORE"
echo "test ROM: $ROM"

#!/usr/bin/env bash
# Build pinned openMSX with the recorded compatibility and emucap host patches.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/../_common/build-lock.sh"
. "$HERE/upstream.lock"

DEFAULT_WORK="$HERE/work"
WORK_INPUT="${EMUCAP_OPENMSX_WORK:-$DEFAULT_WORK}"
CUSTOM_WORK=0
if [ -n "${EMUCAP_OPENMSX_WORK:-}" ]; then
  CUSTOM_WORK=1
fi
[ ! -L "$WORK_INPUT" ] || {
  echo "ERROR: openMSX work path must not be a symlink: $WORK_INPUT" >&2
  exit 1
}
WORK_CREATED=0
if [ ! -d "$WORK_INPUT" ]; then
  WORK_CREATED=1
fi
mkdir -p "$WORK_INPUT"
WORK="$(cd "$WORK_INPUT" && pwd -P)"
OWNER_FILE="$WORK/.emucap-openmsx-work"
work_has_entries() {
  [ -n "$(find "$WORK" -mindepth 1 -maxdepth 1 -print -quit)" ]
}
if [ "$CUSTOM_WORK" = "1" ] && [ ! -f "$OWNER_FILE" ]; then
  if [ "$WORK_CREATED" != "1" ] && work_has_entries; then
    echo "ERROR: EMUCAP_OPENMSX_WORK is not empty or emucap-owned: $WORK" >&2
    echo "       Use an empty build directory or one previously created by this script." >&2
    exit 2
  fi
fi
emucap_acquire_build_lock "${EMUCAP_BUILD_LOCK:-$WORK/.build.lock}" "openMSX"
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

download_checked() {
  local url="$1"
  local expected="$2"
  local output="$3"
  if [ ! -f "$output" ]; then
    curl -fL "$url" -o "$output.part"
    mv "$output.part" "$output"
  fi
  local actual
  actual="$(sha256_path "$output")"
  if [ "$actual" != "$expected" ]; then
    echo "ERROR: digest mismatch for $output" >&2
    echo "  expected=$expected" >&2
    echo "  actual=$actual" >&2
    exit 1
  fi
}

for tool in curl patch perl python3 make; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "ERROR: required build tool is missing: $tool" >&2
    exit 1
  }
done

ARCHIVE="$WORK/openmsx-$OPENMSX_VERSION.tar.gz"
SDL_PATCH="$WORK/openmsx-sdl2-compat.patch"
download_checked "$OPENMSX_URL" "$OPENMSX_SHA256" "$ARCHIVE"
download_checked \
  "$OPENMSX_SDL2_COMPAT_PATCH_URL" \
  "$OPENMSX_SDL2_COMPAT_PATCH_SHA256" \
  "$SDL_PATCH"
EMUCAP_PATCH="$HERE/patches/0001-add-emucap-joystick-override.patch"
FRAME_PROBE_PATCH="$HERE/patches/0002-add-emucap-vdp-frame-probe.patch"
[ -f "$EMUCAP_PATCH" ] || {
  echo "ERROR: missing openMSX emucap patch: $EMUCAP_PATCH" >&2
  exit 1
}
[ -f "$FRAME_PROBE_PATCH" ] || {
  echo "ERROR: missing openMSX frame probe patch: $FRAME_PROBE_PATCH" >&2
  exit 1
}
[ "$(sha256_path "$EMUCAP_PATCH")" = "$OPENMSX_EMUCAP_PATCH_SHA256" ] || {
  echo "ERROR: openMSX emucap patch digest does not match upstream.lock" >&2
  exit 1
}
[ "$(sha256_path "$FRAME_PROBE_PATCH")" = "$OPENMSX_FRAME_PROBE_PATCH_SHA256" ] || {
  echo "ERROR: openMSX frame probe patch digest does not match upstream.lock" >&2
  exit 1
}

SRC="$WORK/openmsx-$OPENMSX_VERSION"
if [ ! -d "$SRC" ]; then
  tar -xzf "$ARCHIVE" -C "$WORK"
fi
[ -f "$SRC/configure" ] || {
  echo "ERROR: incomplete openMSX source tree: $SRC" >&2
  exit 1
}

if patch -d "$SRC" -p1 --forward --dry-run <"$SDL_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$SDL_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$SDL_PATCH" >/dev/null 2>&1; then
  echo "ERROR: SDL2 compatibility patch is neither applicable nor already applied" >&2
  exit 1
fi
if patch -d "$SRC" -p1 --forward --dry-run <"$EMUCAP_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$EMUCAP_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$EMUCAP_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX emucap patch is neither applicable nor already applied" >&2
  exit 1
fi
if patch -d "$SRC" -p1 --forward --dry-run <"$FRAME_PROBE_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$FRAME_PROBE_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$FRAME_PROBE_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX frame probe patch is neither applicable nor already applied" >&2
  exit 1
fi

RASTER_PATCH="$HERE/patches/0003-retain-completed-raster-boundary.patch"
[ "$(sha256_path "$RASTER_PATCH")" = "$OPENMSX_RASTER_PATCH_SHA256" ] || {
  echo "ERROR: openMSX raster patch digest does not match upstream.lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$RASTER_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$RASTER_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$RASTER_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX raster patch is neither applicable nor already applied" >&2
  exit 1
fi

SAVED_TRACE_PATCH="$HERE/patches/0015-arm-before-first-restored-z80-fetch.patch"
PSG_TRACE_PATCH="$HERE/patches/0016-bind-z80-psg-reads-to-dispatch.patch"
PROGRAM_PATCH="$HERE/patches/0017-observe-serviced-program-bytes.patch"
DISK_STATE_PATCH="$HERE/patches/0004-relocate-managed-disk-state.patch"
[ "$(sha256_path "$DISK_STATE_PATCH")" = "$OPENMSX_DISK_STATE_PATCH_SHA256" ] || {
  echo "ERROR: openMSX disk state patch digest does not match upstream.lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$DISK_STATE_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$DISK_STATE_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$DISK_STATE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$SAVED_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PSG_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX disk state patch is neither applicable nor already applied" >&2
  exit 1
fi

REALTIME_PATCH="$HERE/patches/0005-wake-realtime-sync-for-events.patch"
[ "$(sha256_path "$REALTIME_PATCH")" = "$OPENMSX_REALTIME_PATCH_SHA256" ] || {
  echo "ERROR: openMSX realtime patch digest does not match upstream.lock" >&2
  exit 1
}
# Restore this patch's owned files so an older applied revision can be upgraded in place.
tar -xzf "$ARCHIVE" -C "$WORK" \
  "openmsx-$OPENMSX_VERSION/src/RealTime.cc" \
  "openmsx-$OPENMSX_VERSION/src/events/EventDistributor.cc" \
  "openmsx-$OPENMSX_VERSION/src/events/EventDistributor.hh"
if patch -d "$SRC" -p1 --forward --dry-run <"$REALTIME_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$REALTIME_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$REALTIME_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX realtime patch is neither applicable nor already applied" >&2
  exit 1
fi

PKG_CONFIG_PATCH="$HERE/patches/0006-build-pkg-config-with-current-toolchains.patch"
[ "$(sha256_path "$PKG_CONFIG_PATCH")" = "$OPENMSX_PKG_CONFIG_PATCH_SHA256" ] || {
  echo "ERROR: openMSX pkg-config patch digest does not match upstream.lock" >&2
  exit 1
}
tar -xzf "$ARCHIVE" -C "$WORK" \
  "openmsx-$OPENMSX_VERSION/build/3rdparty.mk" \
  "openmsx-$OPENMSX_VERSION/build/libraries.py"
if patch -d "$SRC" -p1 --forward --dry-run <"$PKG_CONFIG_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$PKG_CONFIG_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$PKG_CONFIG_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX pkg-config patch is neither applicable nor already applied" >&2
  exit 1
fi

MSYS2_PATCH="$HERE/patches/0007-recognize-msys2-native-python.patch"
[ "$(sha256_path "$MSYS2_PATCH")" = "$OPENMSX_MSYS2_PATCH_SHA256" ] || {
  echo "ERROR: openMSX MSYS2 patch digest does not match upstream.lock" >&2
  exit 1
}
tar -xzf "$ARCHIVE" -C "$WORK" "openmsx-$OPENMSX_VERSION/build/msysutils.py"
patch -d "$SRC" -p1 --forward <"$MSYS2_PATCH"

LINK_RESPONSE_PATCH="$HERE/patches/0008-link-windows-objects-through-response-file.patch"
[ "$(sha256_path "$LINK_RESPONSE_PATCH")" = "$OPENMSX_LINK_RESPONSE_PATCH_SHA256" ] || {
  echo "ERROR: openMSX link response patch digest does not match upstream.lock" >&2
  exit 1
}
tar -xzf "$ARCHIVE" -C "$WORK" "openmsx-$OPENMSX_VERSION/build/main.mk"
patch -d "$SRC" -p1 --forward <"$LINK_RESPONSE_PATCH"

CONSOLE_PATCH="$HERE/patches/0009-preserve-redirected-windows-output.patch"
[ "$(sha256_path "$CONSOLE_PATCH")" = "$OPENMSX_CONSOLE_PATCH_SHA256" ] || {
  echo "ERROR: openMSX console patch digest does not match upstream.lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$CONSOLE_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$CONSOLE_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$CONSOLE_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX console patch is neither applicable nor already applied" >&2
  exit 1
fi

CPU_CLOCK_PATCH="$HERE/patches/0010-expose-active-cpu-emutime-ticks.patch"
[ "$(sha256_path "$CPU_CLOCK_PATCH")" = "$OPENMSX_CPU_CLOCK_PATCH_SHA256" ] || {
  echo "ERROR: openMSX CPU clock patch digest does not match upstream.lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$CPU_CLOCK_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$CPU_CLOCK_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$CPU_CLOCK_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX CPU clock patch is neither applicable nor already applied" >&2
  exit 1
fi

RESET_TRACE_PATCH="$HERE/patches/0014-arm-z80-warm-reset-before-first-fetch.patch"
ROM_FETCH_PATCH="$HERE/patches/0013-observe-cartridge-fetch-backing.patch"
DISPATCH_PATCH="$HERE/patches/0011-capture-z80-vdp-dispatch.patch"
[ "$(sha256_path "$DISPATCH_PATCH")" = "$OPENMSX_DISPATCH_PATCH_SHA256" ] || {
  echo "ERROR: openMSX Z80 dispatch patch digest does not match upstream.lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$DISPATCH_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$DISPATCH_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$DISPATCH_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$HERE/patches/0012-sample-z80-fetch-slots.patch" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$ROM_FETCH_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$RESET_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$SAVED_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PSG_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX Z80 dispatch patch is neither applicable nor already applied" >&2
  exit 1
fi

FETCH_SLOTS_PATCH="$HERE/patches/0012-sample-z80-fetch-slots.patch"
[ "$(sha256_path "$FETCH_SLOTS_PATCH")" = "$OPENMSX_FETCH_SLOTS_PATCH_SHA256" ] || {
  echo "ERROR: openMSX Z80 fetch slots patch digest does not match upstream.lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$FETCH_SLOTS_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$FETCH_SLOTS_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$FETCH_SLOTS_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$ROM_FETCH_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$RESET_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$SAVED_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PSG_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  echo "ERROR: openMSX Z80 fetch slots patch is neither applicable nor already applied" >&2
  exit 1
fi

[ "$(sha256_path "$ROM_FETCH_PATCH")" = "$OPENMSX_ROM_FETCH_PATCH_SHA256" ] || {
  echo "ERROR: openMSX cartridge fetch patch digest differs from lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$ROM_FETCH_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$ROM_FETCH_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$ROM_FETCH_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$RESET_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$SAVED_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PSG_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  echo "ERROR: cartridge fetch patch is neither applicable nor already applied" >&2
  exit 1
fi

[ "$(sha256_path "$RESET_TRACE_PATCH")" = "$OPENMSX_RESET_TRACE_PATCH_SHA256" ] || {
  echo "ERROR: openMSX reset trace patch digest differs from lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$RESET_TRACE_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$RESET_TRACE_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$RESET_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$SAVED_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PSG_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  echo "ERROR: reset trace patch is neither applicable nor already applied" >&2
  exit 1
fi

[ "$(sha256_path "$SAVED_TRACE_PATCH")" = "$OPENMSX_SAVED_TRACE_PATCH_SHA256" ] || {
  echo "ERROR: openMSX saved trace patch digest differs from lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$SAVED_TRACE_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$SAVED_TRACE_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$SAVED_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PSG_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  echo "ERROR: saved trace patch is neither applicable nor already applied" >&2
  exit 1
fi

[ "$(sha256_path "$PSG_TRACE_PATCH")" = "$OPENMSX_PSG_TRACE_PATCH_SHA256" ] || {
  echo "ERROR: PSG trace patch digest differs from lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$PSG_TRACE_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$PSG_TRACE_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$PSG_TRACE_PATCH" >/dev/null 2>&1 &&
     ! patch -d "$SRC" -p1 --reverse --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  echo "ERROR: PSG trace patch is neither applicable nor already applied" >&2
  exit 1
fi

[ "$(sha256_path "$PROGRAM_PATCH")" = "$OPENMSX_PROGRAM_PATCH_SHA256" ] || {
  echo "ERROR: program read patch differs from lock" >&2
  exit 1
}
if patch -d "$SRC" -p1 --forward --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  patch -d "$SRC" -p1 --forward <"$PROGRAM_PATCH"
elif ! patch -d "$SRC" -p1 --reverse --dry-run <"$PROGRAM_PATCH" >/dev/null 2>&1; then
  echo "ERROR: program read patch cannot be applied" >&2
  exit 1
fi

# make runs in SRC. The prefix is also compiled into the Unix executable
# and shipped in custom.mk, so keep it independent of the builder's checkout.
INSTALL_BASE=install
perl -0pi -e "s{^INSTALL_BASE\\s*[:?+]?=.*\$}{INSTALL_BASE:=$INSTALL_BASE}m" \
  "$SRC/build/custom.mk"
grep -qF "INSTALL_BASE:=$INSTALL_BASE" "$SRC/build/custom.mk" || {
  echo "ERROR: failed to isolate the openMSX install prefix" >&2
  exit 1
}
perl -0pi -e 's{^SYMLINK_FOR_BINARY\s*[:?+]?=.*$}{SYMLINK_FOR_BINARY:=false}m' \
  "$SRC/build/custom.mk"
grep -qxF 'SYMLINK_FOR_BINARY:=false' "$SRC/build/custom.mk" || {
  echo "ERROR: failed to disable openMSX installation outside the work tree" >&2
  exit 1
}

if [ "$(uname)" = "Darwin" ]; then
  command -v brew >/dev/null 2>&1 || {
    echo "ERROR: the macOS build requires Homebrew dependencies" >&2
    exit 1
  }
  for formula in freetype glew libogg libpng libvorbis sdl2-compat sdl2_ttf tcl-tk theora; do
    brew --prefix "$formula" >/dev/null 2>&1 || {
      echo "ERROR: install the Homebrew dependency before building: $formula" >&2
      exit 1
    }
  done
  export TCL_CONFIG="$(brew --prefix tcl-tk)/lib"
fi

JOBS="${EMUCAP_BUILD_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}"
(
  cd "$SRC"
  case "$(uname -s)" in
    MINGW*|MSYS*)
      # Upstream's standalone Windows target bundles its pinned dependencies
      # and machine definitions beside the executable.
      pkg-config --exists glib-2.0 || {
        echo "ERROR: the Windows build requires the MSYS2 GLib development package" >&2
        exit 1
      }
      # bindist's destination is already relative. Keep its child directories
      # relative too: MSYS otherwise rewrites /share and /doc to drive paths
      # before native Python concatenates them with the staging destination.
      # The published Windows payload is x86_64. On Windows ARM, upstream's
      # host probe otherwise selects an aarch64 cross compiler even when this
      # recipe is running in the MINGW64 toolchain.
      # The static dependencies compile the source and staging prefixes into
      # openmsx.exe. Keep their actual install destinations in the work tree.
      export EMUCAP_OPENMSX_SOURCE
      EMUCAP_OPENMSX_SOURCE="$(cygpath -am "$SRC")"
      package_makefiles="-f Makefile -f \"$HERE/portable-paths.mk\""
      if ! make -j "$JOBS" staticbindist OPENMSX_TARGET_CPU=x86_64 \
        MAKEVAR_OVERRIDE_TCL="$package_makefiles" MAKEVAR_OVERRIDE_SDL2="$package_makefiles" \
        INSTALL_SHARE_DIR=share INSTALL_DOC_DIR=doc; then
        find derived -path '*/config/probe.log' -type f -exec cat {} \;
        exit 1
      fi
      ;;
    *)
      ./configure
      make -j "$JOBS"
      ;;
  esac
  case "$(uname -s)" in
    Darwin|MINGW*|MSYS*) ;;
    *)
    # The launcher resolves share/ next to the installed bin/ directory.
    make install DESTDIR= OPENMSX_INSTALL="$INSTALL_BASE" \
      INSTALL_BINARY_DIR="$INSTALL_BASE/bin" INSTALL_SHARE_DIR="$INSTALL_BASE/share" \
      INSTALL_DOC_DIR="$INSTALL_BASE/doc"
      ;;
  esac
)

case "$(uname -s)" in
  Darwin) BINARY="$(find "$SRC/derived" -type f -path '*/openMSX.app/Contents/MacOS/openmsx' -print -quit)" ;;
  MINGW*|MSYS*) BINARY="$(find "$SRC/derived" -type f -path '*/bindist/*' -name openmsx.exe -print -quit)" ;;
  *) BINARY="$(find "$SRC/derived" -type f -name openmsx -perm -u+x -print -quit)" ;;
esac
[ -n "$BINARY" ] && [ -x "$BINARY" ] || {
  echo "ERROR: openMSX executable was not produced" >&2
  exit 1
}
CHECK_HOME="$WORK/testconfig/home"
CHECK_DATA="$WORK/testconfig/share"
mkdir -p "$CHECK_HOME" "$CHECK_DATA"
case "$(uname -s)" in
  Darwin|MINGW*|MSYS*) ;;
  *) export OPENMSX_SYSTEM_DATA="$SRC/$INSTALL_BASE/share" ;;
esac
env HOME="$CHECK_HOME" OPENMSX_HOME="$CHECK_HOME" OPENMSX_USER_DATA="$CHECK_DATA" \
  "$BINARY" -testconfig

BUILD_DIR="$(dirname "$BINARY")"
SIDECAR="$BUILD_DIR/emucap-openmsx-build.json"
{
  printf '{\n'
  printf '  "upstream": "%s",\n' "$OPENMSX_URL"
  printf '  "version": "%s",\n' "$OPENMSX_VERSION"
  printf '  "host_api": %s,\n' "$OPENMSX_HOST_API"
  printf '  "archive_sha256": "%s",\n' "$OPENMSX_SHA256"
  printf '  "sdl2_compat_patch_sha256": "%s",\n' "$OPENMSX_SDL2_COMPAT_PATCH_SHA256"
  printf '  "emucap_patch_sha256": "%s",\n' "$OPENMSX_EMUCAP_PATCH_SHA256"
  printf '  "frame_probe_patch_sha256": "%s",\n' "$OPENMSX_FRAME_PROBE_PATCH_SHA256"
  printf '  "raster_patch_sha256": "%s",\n' "$OPENMSX_RASTER_PATCH_SHA256"
  printf '  "disk_state_patch_sha256": "%s",\n' "$OPENMSX_DISK_STATE_PATCH_SHA256"
  printf '  "pkg_config_patch_sha256": "%s",\n' "$OPENMSX_PKG_CONFIG_PATCH_SHA256"
  printf '  "msys2_patch_sha256": "%s",\n' "$OPENMSX_MSYS2_PATCH_SHA256"
  printf '  "realtime_patch_sha256": "%s",\n' "$OPENMSX_REALTIME_PATCH_SHA256"
  printf '  "console_patch_sha256": "%s",\n' "$OPENMSX_CONSOLE_PATCH_SHA256"
  printf '  "link_response_patch_sha256": "%s",\n' "$OPENMSX_LINK_RESPONSE_PATCH_SHA256"
  printf '  "cpu_clock_patch_sha256": "%s",\n' "$OPENMSX_CPU_CLOCK_PATCH_SHA256"
  printf '  "binary_sha256": "%s",\n' "$(sha256_path "$BINARY")"
  printf '  "dispatch_patch_sha256": "%s",\n' "$OPENMSX_DISPATCH_PATCH_SHA256"
  printf '  "fetch_slots_patch_sha256": "%s",\n' "$OPENMSX_FETCH_SLOTS_PATCH_SHA256"
  printf '  "rom_fetch_patch_sha256": "%s",\n' "$OPENMSX_ROM_FETCH_PATCH_SHA256"
  printf '  "saved_trace_patch_sha256": "%s",\n' "$OPENMSX_SAVED_TRACE_PATCH_SHA256"
  printf '  "program_patch_sha256": "%s",\n' "$OPENMSX_PROGRAM_PATCH_SHA256"
  printf '  "psg_trace_patch_sha256": "%s",\n' "$OPENMSX_PSG_TRACE_PATCH_SHA256"
  printf '  "reset_trace_patch_sha256": "%s",\n' "$OPENMSX_RESET_TRACE_PATCH_SHA256"
  printf '  "native_patch": true\n'
  printf '}\n'
} >"$SIDECAR"

echo "built: $BINARY"
echo "metadata: $SIDECAR"

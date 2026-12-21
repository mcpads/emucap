#!/usr/bin/env bash
# Run the pinned Unix recipe in its original directory so its relative patches
# still resolve. Only the configuration string exposed by FFmpeg needs editing.
set -euo pipefail
recipe="$1"
prefix="$2"
portable="$(mktemp "$recipe.emucap.XXXXXX")"
trap 'rm -f "$portable"' EXIT
normalize=$(cat <<'SCRIPT'
    EMUCAP_PREFIX="$INSTALLDIR" perl -pi -e '
      if (/^#define FFMPEG_CONFIGURATION /) {
        $changed += s/--prefix=\Q$ENV{EMUCAP_PREFIX}\E/--prefix=./g;
      }
      END { die "unexpected FFmpeg configuration\n" unless $changed == 1 }
    ' config.h
SCRIPT
)
EMUCAP_NORMALIZE="$normalize" awk '
  { print }
  /^[[:space:]]*--enable-protocol=file$/ { print ENVIRON["EMUCAP_NORMALIZE"]; anchors++ }
  END { if (anchors != 1) exit 1 }
' "$recipe" > "$portable" || { echo "Unexpected pinned FFmpeg recipe" >&2; exit 1; }

mapping="-ffile-prefix-map=$(pwd -P)=pcsx2-deps"
export CFLAGS="${CFLAGS:+$CFLAGS }$mapping" CXXFLAGS="${CXXFLAGS:+$CXXFLAGS }$mapping"
export LDFLAGS="${LDFLAGS:+$LDFLAGS }-Wl,-S"
bash "$portable" "$prefix"
if [ "$(uname -s)" = Linux ]; then
  # NASM stores absolute input names in local ELF file symbols, outside clang's maps.
  for library in libjpeg.so.62 libturbojpeg.so; do
    if [ -f "$prefix/lib/$library" ]; then
      strip --strip-unneeded "$(readlink -f "$prefix/lib/$library")"
    fi
  done
fi

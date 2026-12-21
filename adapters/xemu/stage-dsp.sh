# xemu-project/dsp56300 release assets required by xemu v0.8.141.
# Sourced by build.sh after sha256_file and PYTHON have been selected.
xemu_dsp_target() {
  if [ "$1" = win64-cross ]; then
    echo x86_64-pc-windows-gnu
    return
  fi
  local cpu="$3"
  case "$cpu" in
    arm64) cpu=aarch64 ;;
    AMD64|amd64) cpu=x86_64 ;;
  esac
  case "$2" in
    Linux) echo "$cpu-unknown-linux-gnu" ;;
    Darwin) echo "$cpu-apple-darwin" ;;
    CYGWIN*|MINGW*|MSYS*|Windows)
      if [ "$cpu" = aarch64 ]; then echo aarch64-pc-windows-gnullvm
      else echo "$cpu-pc-windows-gnu"; fi ;;
    FreeBSD) return 0 ;; # Upstream builds from source.
    *) echo "Unsupported xemu build system: $2" >&2; return 1 ;;
  esac
}

xemu_stage_dsp() {
  local directory="$1" target="$2" version=0.1.3 digest archive
  case "$target" in
    aarch64-apple-darwin) digest=1636d6f629a44a3f2384589a85142a5c5ea284d520df456403d34cc8aee5dac7 ;;
    aarch64-pc-windows-gnullvm) digest=bbc2ee95907a543cb23d72e4b3793b8d778a2e290e23b3d421ae761b1966e2a5 ;;
    aarch64-unknown-linux-gnu) digest=f880608456390771720d2c257bdc2e97a79d4da043cbc8822d112f9f01e2003c ;;
    x86_64-apple-darwin) digest=76d973ab01e9097a37acc52f3bfc5c95259dcc3445acc797f4eee9735c9e5252 ;;
    x86_64-pc-windows-gnu) digest=ff031c6daf89f4c2c78a5943920bf483b044e8ec805feaf1efe32c80f991b09c ;;
    x86_64-unknown-linux-gnu) digest=04aff4e070913205a7913d8d8a6076f99150c347d21df584b76b436ed5170fc8 ;;
    *) echo "No pinned DSP digest for $target" >&2; return 1 ;;
  esac
  if ! grep -Fqx "project('dsp56300', version: '$version')" "$directory/meson.build"; then
    echo "xemu DSP version changed, review the release digests" >&2
    return 1
  fi
  archive="$directory/dsp56300-$version-$target.tar.gz"
  if [ -L "$archive" ]; then
    echo "Unexpected DSP archive symlink" >&2
    return 1
  fi
  if [ -e "$archive" ] && [ ! -f "$archive" ]; then
    echo "Expected a regular DSP archive" >&2
    return 1
  fi
  if [ ! -f "$archive" ]; then
    # The pinned Windows cross image has Python but no curl executable.
    (
      tmp="$(mktemp "$directory/.dsp.XXXXXXXX")" || exit 1
      trap 'rm -f -- "$tmp"' EXIT
      "$PYTHON" -c 'import sys, urllib.request; urllib.request.urlretrieve(*sys.argv[1:])' \
        "https://github.com/xemu-project/dsp56300/releases/download/v$version/${archive##*/}" "$tmp" || exit 1
      if [ "$(sha256_file "$tmp")" != "$digest" ]; then
        echo "Incorrect SHA-256 for ${archive##*/}" >&2
        exit 1
      fi
      mv "$tmp" "$archive"
    ) || return 1
  elif [ "$(sha256_file "$archive")" != "$digest" ]; then
    echo "Incorrect SHA-256 for ${archive##*/}" >&2
    return 1
  fi
  printf '%s\n' "$archive"
}

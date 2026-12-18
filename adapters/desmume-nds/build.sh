#!/usr/bin/env bash
# Build a headless DeSmuME CLI (Nintendo DS) with the ARM9/ARM7 GDB stubs, for emucap.
#
# The upstream desmume-cli creates an X11/SDL OpenGL window unconditionally, so it
# cannot run without a display. This build applies a repo-owned headless patch
# (patches/0001-headless-cli.patch) that drops X11 and gates window/renderer
# creation, leaving the emulation loop + GDB stub. The emucap NDS bridge then
# drives it over GDB-RSP.
#
# EMUCAP_DESMUME_SRC is treated as read-only input; the patch and build/ happen in
# an emucap-owned work tree.
#
# Optional environment:
#   EMUCAP_DESMUME_SRC=/path/to/desmume        read-only upstream checkout to copy from
#   EMUCAP_DESMUME_WORK=/path/to/worktree       default: adapters/desmume-nds/work
#   DESMUME_JOBS=<n>                            parallel build jobs (default: CPU count)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/../_common/build-lock.sh"
. "$HERE/upstream.lock"
PATCH="$HERE/patches/0001-headless-cli.patch"
PATCH2="$HERE/patches/0002-emucap-hooks.patch"
PATCH3="$HERE/patches/0003-emucap-state-disasm.patch"
PATCH4="$HERE/patches/0004-emucap-reset.patch"
PATCH5="$HERE/patches/0005-emucap-touch.patch"
PATCH6="$HERE/patches/0006-emucap-gdb-bufmax.patch"
PATCH7="$HERE/patches/0007-emucap-input-status.patch"
PATCH8="$HERE/patches/0008-emucap-gdb-io-deadline.patch"
PATCH9="$HERE/patches/0009-emucap-gdb-no-sigpipe.patch"
PATCH10="$HERE/patches/0010-emucap-shared-scheduler-state.patch"
PATCH11="$HERE/patches/0011-emucap-vblank-frame-step.patch"
PATCH12="$HERE/patches/0012-emucap-agent-pacing.patch"
PATCH13="$HERE/patches/0013-emucap-memory-batch.patch"
PATCH14="$HERE/patches/0014-reanchor-pacing-on-resume.patch"
PATCH15="$HERE/patches/0015-emucap-shared-halt-proof.patch"
PATCH16="$HERE/patches/0016-coherent-pacing-owner.patch"
PATCH17="$HERE/patches/0017-pacing-transaction-response.patch"
PATCH18="$HERE/patches/0018-link-windows-debugger-sockets.patch"
PATCH19="$HERE/patches/0019-use-windows-sockets-in-sdl-core.patch"
PATCH20="$HERE/patches/0020-use-windows-mkdir-in-sdl-core.patch"
PATCH21="$HERE/patches/0021-select-windows-jit-memory.patch"
PATCH22="$HERE/patches/0022-preserve-render-history.patch"
PATCH23="$HERE/patches/0023-emucap-gdb-loopback-auth.patch"
PATCH24="$HERE/patches/0024-emucap-gdb-candidate-admission.patch"
PATCH25="$HERE/patches/0025-sample-parked-scheduler-clock.patch"
PATCH26="$HERE/patches/0026-attach-native-instruction-stop.patch"
PATCH27="$HERE/patches/0027-record-dual-interpreter-dispatch.patch"
PATCH28="$HERE/patches/0028-observe-guest-key-reads.patch"
PATCH29="$HERE/patches/0029-observe-accepted-irq-and-return.patch"
PATCH30="$HERE/patches/0030-park-and-arm-the-direct-boot-entry.patch"
PATCH31="$HERE/patches/0031-retain-joint-frame-irq-transitions.patch"
PATCH32="$HERE/patches/0032-arm-both-cpus-at-the-restored-scheduler.patch"
PATCH33="$HERE/patches/0033-bind-saved-state-to-managed-media-and-firmware.patch"
PATCH34="$HERE/patches/0034-carry-declared-keypad-plan-across-vblank.patch"
PATCH35="$HERE/patches/0035-record-main-ram-dma-beats-at-the-joint-dispatch-frontier.patch"
PATCH36="$HERE/patches/0036-record-dma-completion-and-irq-attribution.patch"
PATCH37="$HERE/patches/0037-observe-main-ram-word-writes-and-decoded-fetches.patch"
PATCH38="$HERE/patches/0038-bind-optional-rtc-to-restored-scheduler-time.patch"
PATCH39="$HERE/patches/0039-handle-windows-separators-in-the-headless-cli.patch"
WORK_INPUT="${EMUCAP_DESMUME_WORK:-$HERE/work}"
[ ! -L "$WORK_INPUT" ] || { echo "ERROR: DeSmuME work path must not be a symlink: $WORK_INPUT" >&2; exit 1; }
mkdir -p "$WORK_INPUT"
WORK="$(cd "$WORK_INPUT" && pwd -P)"
SRC="$WORK/src"
POSIX="$SRC/desmume/src/frontend/posix"
BUILD="$POSIX/build-headless"
JOBS="${DESMUME_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}"

[ -f "$PATCH" ] || { echo "ERROR: headless patch not found: $PATCH" >&2; exit 1; }
[ -f "$PATCH2" ] || { echo "ERROR: emucap hooks patch not found: $PATCH2" >&2; exit 1; }
[ -f "$PATCH3" ] || { echo "ERROR: emucap state/disasm patch not found: $PATCH3" >&2; exit 1; }
[ -f "$PATCH4" ] || { echo "ERROR: emucap reset patch not found: $PATCH4" >&2; exit 1; }
[ -f "$PATCH5" ] || { echo "ERROR: emucap touch patch not found: $PATCH5" >&2; exit 1; }
[ -f "$PATCH6" ] || { echo "ERROR: emucap gdb-bufmax patch not found: $PATCH6" >&2; exit 1; }
[ -f "$PATCH7" ] || { echo "ERROR: emucap input-status patch not found: $PATCH7" >&2; exit 1; }
[ -f "$PATCH8" ] || { echo "ERROR: emucap gdb I/O deadline patch not found: $PATCH8" >&2; exit 1; }
[ -f "$PATCH9" ] || { echo "ERROR: emucap gdb SIGPIPE patch not found: $PATCH9" >&2; exit 1; }
[ -f "$PATCH10" ] || { echo "ERROR: emucap shared-scheduler state patch not found: $PATCH10" >&2; exit 1; }
[ -f "$PATCH11" ] || { echo "ERROR: emucap VBlank frame-step patch not found: $PATCH11" >&2; exit 1; }
[ -f "$PATCH12" ] || { echo "ERROR: emucap agent pacing patch not found: $PATCH12" >&2; exit 1; }
[ -f "$PATCH23" ] || { echo "ERROR: emucap GDB authentication patch not found: $PATCH23" >&2; exit 1; }

if command -v shasum >/dev/null 2>&1; then
  ACTUAL_PATCHSET_SHA256="$(
    for patch in "$PATCH" "$PATCH2" "$PATCH3" "$PATCH4" "$PATCH5" \
      "$PATCH6" "$PATCH7" "$PATCH8" "$PATCH9" "$PATCH10" "$PATCH11" "$PATCH12" "$PATCH13" "$PATCH14" "$PATCH15" "$PATCH16" "$PATCH17" "$PATCH18" "$PATCH19" "$PATCH20" "$PATCH21" "$PATCH22" "$PATCH23" "$PATCH24" "$PATCH25" "$PATCH26" "$PATCH27" "$PATCH28" "$PATCH29" "$PATCH30" "$PATCH31" "$PATCH32" "$PATCH33" "$PATCH34" "$PATCH35" "$PATCH36" "$PATCH37" "$PATCH38" "$PATCH39"; do
      cat "$patch"
    done | shasum -a 256 | awk '{print $1}'
  )"
elif command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_PATCHSET_SHA256="$(
    for patch in "$PATCH" "$PATCH2" "$PATCH3" "$PATCH4" "$PATCH5" \
      "$PATCH6" "$PATCH7" "$PATCH8" "$PATCH9" "$PATCH10" "$PATCH11" "$PATCH12" "$PATCH13" "$PATCH14" "$PATCH15" "$PATCH16" "$PATCH17" "$PATCH18" "$PATCH19" "$PATCH20" "$PATCH21" "$PATCH22" "$PATCH23" "$PATCH24" "$PATCH25" "$PATCH26" "$PATCH27" "$PATCH28" "$PATCH29" "$PATCH30" "$PATCH31" "$PATCH32" "$PATCH33" "$PATCH34" "$PATCH35" "$PATCH36" "$PATCH37" "$PATCH38" "$PATCH39"; do
      cat "$patch"
    done | sha256sum | awk '{print $1}'
  )"
else
  echo "ERROR: shasum or sha256sum is required" >&2
  exit 1
fi
[ "$ACTUAL_PATCHSET_SHA256" = "$DESMUME_PATCHSET_SHA256" ] || {
  echo "ERROR: DeSmuME patch stack does not match upstream.lock" >&2
  exit 1
}

for tool in meson ninja git; do
  command -v "$tool" >/dev/null 2>&1 || { echo "ERROR: missing build tool: $tool (macOS: brew install $tool)" >&2; exit 1; }
done

emucap_acquire_build_lock "${EMUCAP_BUILD_LOCK:-$WORK/.build.lock}" "DeSmuME"

# 1. Work-tree source: prefer a read-only EMUCAP_DESMUME_SRC copy, else clone the pinned upstream.
if [ ! -d "$SRC/.git" ]; then
  if [ -n "${EMUCAP_DESMUME_SRC:-}" ]; then
    [ -d "$EMUCAP_DESMUME_SRC/.git" ] || { echo "ERROR: EMUCAP_DESMUME_SRC is not a git checkout: $EMUCAP_DESMUME_SRC" >&2; exit 1; }
    echo "→ DeSmuME work tree from EMUCAP_DESMUME_SRC (read-only copy): $EMUCAP_DESMUME_SRC"
    rm -rf "$SRC"
    git clone --local "$EMUCAP_DESMUME_SRC" "$SRC"
    src_rev="$(git -C "$SRC" rev-parse HEAD)"
    [ "$src_rev" = "$DESMUME_COMMIT" ] || echo "WARNING: EMUCAP_DESMUME_SRC HEAD $src_rev != supported $DESMUME_COMMIT — the owned copy will switch to the supported pin." >&2
  else
    echo "→ cloning DeSmuME upstream (pinned $DESMUME_COMMIT)"
    git init -q "$SRC"
    git -C "$SRC" fetch -q --depth 1 "$DESMUME_REPO" "$DESMUME_COMMIT"
    git -C "$SRC" checkout -q FETCH_HEAD
    got="$(git -C "$SRC" rev-parse HEAD)"
    [ "$got" = "$DESMUME_COMMIT" ] || { echo "ERROR: DeSmuME revision mismatch: got $got expected $DESMUME_COMMIT" >&2; exit 1; }
  fi
fi
# Reused work trees must build the locked revision too. Only this owned clone is changed;
# EMUCAP_DESMUME_SRC remains read-only and untracked build outputs are preserved.
if [ "$(git -C "$SRC" rev-parse HEAD)" != "$DESMUME_COMMIT" ]; then
  if ! git -C "$SRC" cat-file -e "$DESMUME_COMMIT^{commit}" 2>/dev/null; then
    git -C "$SRC" fetch -q --depth 1 "$DESMUME_REPO" "$DESMUME_COMMIT"
  fi
  git -C "$SRC" checkout -q --force --detach "$DESMUME_COMMIT"
fi
[ "$(git -C "$SRC" rev-parse HEAD)" = "$DESMUME_COMMIT" ] || {
  echo "ERROR: DeSmuME work tree does not match upstream.lock" >&2
  exit 1
}
[ -d "$POSIX" ] || { echo "ERROR: desmume posix frontend missing: $POSIX (bad checkout?)" >&2; exit 1; }

# 2. Apply the repo-owned patch stack from the pristine upstream baseline.
#    0001 = headless CLI (X11/window removal); 0002 = emucap GDB-stub hooks
#    (screenshot + input custom RSP commands); 0003 = emucap state/disasm hooks
#    (savestate + disassemble custom RSP commands). Later patches add reset, touch, buffer bounds,
#    input ownership, and bounded GDB socket I/O. They extend the same gdbstub.cpp regions, so the
#    patches form one ordered stack.
#    Because later hunks sit adjacent to earlier ones, a per-patch reverse-check cannot tell
#    "already applied" from "conflict" once the stack is on disk. Instead we reset the
#    tracked sources to the clone's HEAD (dropping any prior application; untracked
#    build-headless/ artifacts are kept) and re-apply the whole stack forward. This is
#    idempotent by construction — every build reproduces the same patched tree.
cd "$SRC"
git checkout -- .
# Remove every file introduced by the locked patch stack while preserving unrelated
# untracked build artifacts. Keeping this list derived from the patches makes a
# reused work tree as reproducible as a fresh clone when a later patch adds a file.
for patch in "$PATCH" "$PATCH2" "$PATCH3" "$PATCH4" "$PATCH5" \
  "$PATCH6" "$PATCH7" "$PATCH8" "$PATCH9" "$PATCH10" "$PATCH11" "$PATCH12" \
  "$PATCH13" "$PATCH14" "$PATCH15" "$PATCH16" "$PATCH17" "$PATCH18" \
  "$PATCH19" "$PATCH20" "$PATCH21" "$PATCH22" "$PATCH23" "$PATCH24" "$PATCH25" "$PATCH26" "$PATCH27" "$PATCH28" "$PATCH29" "$PATCH30" "$PATCH31" "$PATCH32" "$PATCH33" "$PATCH34" "$PATCH35" "$PATCH36" "$PATCH37" "$PATCH38" "$PATCH39"; do
  while IFS= read -r added_file; do
    case "$added_file" in
      desmume/*) rm -f -- "$added_file" ;;
      *)
        echo "ERROR: patch adds a file outside the DeSmuME source tree: $added_file" >&2
        exit 1
        ;;
    esac
  done < <(awk '/^--- \/dev\/null$/{getline; sub(/^\+\+\+ b\//, ""); print}' "$patch")
done
for entry in \
  "$PATCH|headless patch (0001)" \
  "$PATCH2|emucap hooks patch (0002)" \
  "$PATCH3|emucap state/disasm patch (0003)" \
  "$PATCH4|emucap reset patch (0004)" \
  "$PATCH5|emucap touch patch (0005)" \
  "$PATCH6|emucap gdb-bufmax patch (0006)" \
  "$PATCH7|emucap input-status patch (0007)" \
  "$PATCH8|emucap gdb I/O deadline patch (0008)" \
  "$PATCH9|emucap gdb SIGPIPE patch (0009)" \
  "$PATCH10|emucap shared-scheduler state patch (0010)" \
  "$PATCH11|emucap VBlank frame-step patch (0011)" \
  "$PATCH12|emucap agent pacing patch (0012)" \
  "$PATCH13|emucap memory batch patch (0013)" \
  "$PATCH14|resume pacing anchor patch (0014)" \
  "$PATCH15|shared scheduler halt proof patch (0015)" \
  "$PATCH16|coherent pacing owner patch (0016)" \
  "$PATCH17|pacing transaction response patch (0017)" \
  "$PATCH18|Windows debugger socket linkage patch (0018)" \
  "$PATCH19|Windows SDL core socket selection patch (0019)" \
  "$PATCH20|Windows SDL core directory creation patch (0020)" \
  "$PATCH21|Windows JIT memory selection patch (0021)" \
  "$PATCH22|Exact geometry render history patch (0022)" \
  "$PATCH23|GDB loopback authentication patch (0023)" \
  "$PATCH24|GDB bounded candidate admission patch (0024)" \
  "$PATCH25|shared scheduler clock sample (0025)" \
  "$PATCH26|native instruction stop (0026)" \
  "$PATCH27|dual interpreter dispatch recording (0027)" \
  "$PATCH28|guest keypad reads (0028)" \
  "$PATCH29|accepted IRQ and exception return (0029)" \
  "$PATCH30|direct executable entry (0030)" \
  "$PATCH31|dedicated joint IRQ frame archive (0031)" \
  "$PATCH32|restored scheduler interval (0032)" \
  "$PATCH33|saved cartridge and firmware identity (0033)" \
  "$PATCH34|multi-frame DS key plan (0034)" \
  "$PATCH35|main RAM DMA service (0035)" \
  "$PATCH36|DMA completion IRQ source and CPU acceptance (0036)" \
  "$PATCH37|selected main RAM execution provenance (0037)" \
  "$PATCH38|optional fixed RTC from scheduler time (0038)" \
  "$PATCH39|native path separators in the Windows CLI (0039)"; do
  patch="${entry%%|*}"
  label="${entry#*|}"
  echo "→ applying $label"
  git apply --check "$patch" || { echo "ERROR: $label does not apply cleanly (upstream drift?)" >&2; exit 1; }
  git apply "$patch"
done

# 3. Native build env (strip homebrew-LLVM pollution; the native build needs Apple clang on macOS).
. "$HERE/../_common/build-env.sh"
emucap_scrub_build_env

# 4. Configure + build the headless CLI with the GDB stub (gdb-stub forces the interpreter).
# Dependency paths found at setup go stale when the host package manager upgrades them, so an
# existing build directory is reconfigured every time without cached dependency lookups.
# Unchanged commands keep their objects.
RECONFIGURE=""
[ -f "$BUILD/build.ninja" ] && RECONFIGURE="--reconfigure --clearcache"
echo "→ meson setup $RECONFIGURE ($BUILD)"
# An optimized build: the unoptimized default capped the interpreter near 68 frames per second,
# below any target above 100 percent. Keep the same optimization level without
# embedding the producer's source and build directories as debug information.
( cd "$POSIX" && meson setup $RECONFIGURE build-headless \
    -Doptimization=2 -Ddebug=false \
    -Dfrontend-cli=true -Dgdb-stub=true \
    -Dfrontend-gtk=false -Dfrontend-gtk2=false -Dwifi=false )
echo "→ ninja (-j$JOBS)"
ninja -C "$BUILD" -j"$JOBS"

BIN="$BUILD/cli/desmume-cli"
case "$(uname -s)" in MINGW*|MSYS*) BIN="$BIN.exe" ;; esac
[ -x "$BIN" ] || { echo "ERROR: build did not produce $BIN" >&2; exit 1; }
python3 - "$BIN" "$DESMUME_REPO" "$DESMUME_COMMIT" "$DESMUME_PATCHSET_SHA256" <<'PYMETA'
import hashlib, json, os, pathlib, sys, tempfile
binary, upstream, commit, patchset = sys.argv[1:]
binary = pathlib.Path(binary)
with binary.open("rb") as stream:
    digest = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(chunk)
metadata = dict(upstream=upstream, commit=commit, patchset_sha256=patchset, binary_sha256=digest.hexdigest())
with tempfile.NamedTemporaryFile("w", encoding="utf-8", dir=binary.parent, delete=False) as dest:
    json.dump(metadata, dest, indent=2)
    dest.write("\n")
os.replace(dest.name, binary.parent / "emucap-desmume-build.json")
PYMETA
echo "OK: $BIN"

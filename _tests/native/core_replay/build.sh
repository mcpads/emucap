#!/usr/bin/env bash
# Build the committed tree in a private directory. Only linux.tar.gz goes to the guest.
set -euo pipefail
umask 077
if [[ $(ulimit -n) != unlimited ]] && (( $(ulimit -n) < 8192 )); then
    ulimit -n 8192 || echo 'Could not raise the open-file limit' >&2
fi
cd "$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
job=$(mktemp -d /tmp/emucap-x64.XXXXXXXX)
revision=$(git rev-parse --verify HEAD)
target=x86_64-unknown-linux-gnu
printf 'Building %s in %s\n' "$revision" "$job" >&2
mkdir "$job/src"
git archive "$revision" Cargo.toml Cargo.lock build.rs src tests adapters contracts |
    tar -xf - -C "$job/src"
(
    cd "$job/src"
    export EMUCAP_BUILD_REVISION="$revision" CARGO_TARGET_DIR="$job/target" CARGO_INCREMENTAL=0
    export ZIG_GLOBAL_CACHE_DIR="$job/zig" RUSTFLAGS="-Dwarnings"
    cargo zigbuild --locked --release --target "$target" --all-targets \
        --message-format=json-render-diagnostics -j "${EMUCAP_CROSS_JOBS:-3}" > "$job/$target.jsonl"
)
python3 _tests/native/core_replay/bundle.py "$job" "$revision"

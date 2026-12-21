#!/usr/bin/env bash
# Exercise Cargo's actual invalidation rules with a dependency-free consumer.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR EMUCAP_BUILD_REVISION
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_OPTIONAL_LOCKS=0

fixture() {
  mkdir -p "$1/src"
  cd "$1"
  export CARGO_TARGET_DIR="$PWD/target"
  printf '/target\n' > .gitignore
  printf '[package]\nname="revision-probe"\nversion="0.1.0"\nedition="2021"\n' > Cargo.toml
  cp "$root/build.rs" .
  echo 'fn main() { println!("{}", include_str!(concat!(env!("OUT_DIR"), "/emucap_build_hash"))); }' > src/main.rs
  cargo generate-lockfile --offline
}

expect_revision() {
  local actual
  actual="$(cargo run --quiet --frozen)"
  if [ "$actual" != "$1" ]; then
    echo "expected revision $1, got $actual" >&2
    exit 1
  fi
  cargo build --frozen --message-format=json > "$scratch/build.jsonl"
  if grep -q '"fresh":false' "$scratch/build.jsonl"; then
    echo "unchanged revision $actual recompiled" >&2
    exit 1
  fi
}

for layout in checkout separate; do
  fixture "$scratch/$layout source"
  if [ "$layout" = separate ]; then
    git init -q --separate-git-dir="$scratch/metadata"
    git config core.logAllRefUpdates false
  else
    git init -q
  fi
  git config user.name Fixture
  git config user.email fixture@example.invalid
  git add .
  git commit -qm initial
  revision="$(git rev-parse --short HEAD)"
  expect_revision "$revision"
  echo '// unstaged' >> src/main.rs
  expect_revision "$revision-dirty"
  git restore src/main.rs
  expect_revision "$revision"
  echo '// new module' > src/extra.rs
  expect_revision "$revision-dirty"
  git add src/extra.rs
  expect_revision "$revision-dirty"
  git commit -qm module
  expect_revision "$(git rev-parse --short HEAD)"
done

# An unpacked source tree inside a different repository cannot inherit its ID.
fixture "$PWD/unpacked"
expect_revision unknown
EMUCAP_BUILD_REVISION=exported expect_revision exported
echo 'Cargo revision and incremental build checks passed'

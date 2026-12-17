#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
test "$(uname -sm)" = 'Linux x86_64'
test "$(id -u)" != 0
uname -smr
grep '^PRETTY_NAME=' /etc/os-release
awk -F: '/^model name/{print $2; exit}' /proc/cpuinfo
sha256sum --check --strict --quiet SHA256SUMS
EMUCAP_EXPECT_SERVER_BUILD=$(cat revision)
CARGO_BIN_EXE_emucap="$(cat release)/emucap"
test "$CARGO_BIN_EXE_emucap" = "$PWD/target/x86_64-unknown-linux-gnu/release/emucap"
export EMUCAP_EXPECT_SERVER_BUILD CARGO_BIN_EXE_emucap
printf 'revision %s\n' "$EMUCAP_EXPECT_SERVER_BUILD"

rc=0
log=$(mktemp)
trap 'rm -f "$log"' EXIT
while IFS= read -r executable; do
    printf '\n=== %s ===\n' "$executable"
    "./$executable" --test-threads=3 --quiet </dev/null | tee -a "$log" || rc=1
done < tests.list

# Nested invocations of individual tests report a nonzero filtered count.
awk -v expected="$(wc -l < tests.list)" '
    /^test result: / && $12 == 0 { suites++; passed+=$4; failed+=$6; ignored+=$8 }
    END {
        printf "%d executables, %d passed, %d failed, %d ignored\n", suites, passed, failed, ignored
        if (suites != expected || !passed || failed) exit 1
    }
' "$log" || rc=1
exit "$rc"

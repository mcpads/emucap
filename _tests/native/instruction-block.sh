#!/usr/bin/env bash
# Rebuild independent native writer & Rust reader, then compare two physical partitions.
set -euo pipefail
cd "$(dirname "$0")/../.."
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
"${CXX:-c++}" -std=c++17 -O3 adapters/_common/instruction_block_fixture.cpp -o "$scratch/writer"
rows=${EIB_ROWS:-20000}
for split in 0 997; do
    "$scratch/writer" "$rows" "$split" > "$scratch/blocks"
    wc -c < "$scratch/blocks"
    EIB_FIXTURE="$scratch/blocks" EIB_ROWS="$rows" cargo test --release --lib bundle::instruction_block::tests::decode_native_fixture -- --ignored --exact --nocapture | tee "$scratch/result-$split"
    sed -n 's/.*stream=\([0-9a-f]\{64\}\).*/\1/p' "$scratch/result-$split" > "$scratch/hash-$split"
    test -s "$scratch/hash-$split"
done
cmp "$scratch/hash-0" "$scratch/hash-997"

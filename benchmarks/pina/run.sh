#!/usr/bin/env sh
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
src="$root/benchmarks/pina"
build="$root/target/pina-adapter"
inputs=${1:-"$root/target/protocol-reports"}
raw=${2:-"$root/target/head-to-head/pina"}
mkdir -p "$build"
cp "$src/Cargo.toml" "$src/main.rs" "$build"
patch --silent --fuzz=0 --output="$build/Cargo.lock" "$root/Cargo.lock" "$src/lock.patch"
cargo run --locked --manifest-path "$build/Cargo.toml" --target-dir "$root/target" \
    --bin pina-benchmark -- "$raw" "$inputs"/*.json
PYTHONDONTWRITEBYTECODE=1 python3 "$src/verify.py" --inputs "$inputs" --raw "$raw" \
    --oracle "$root/fixtures/protocols/agave-4.2.2.json"

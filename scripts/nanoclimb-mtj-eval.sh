#!/usr/bin/env bash
# NanoClimb evaluates the keep file in a clean workspace.
set -euo pipefail
cargo test --locked -q -p telemetry-format >&2
cargo build --locked -q --release -p telemetry-format --example bench_jsonl
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
export TMPDIR="$dir"
bin="${CARGO_TARGET_DIR:-target}/release/examples/bench_jsonl"
for _ in 1 2 3 4 5; do "$bin"; done | awk '
/^grid write / {
  s=$0; sub(/^.*\): /,"",s); sub(/ .*/,"",s);
  if (s ~ /ms$/) ms=s+0; else if(s ~ /µs$/) ms=(s+0)/1000;
  else if(s ~ /^[0-9.]+s$/) ms=(s+0)*1000; else exit 1;
  print ms; n++
}
END { if(n != 5) exit 1 }' | sort -n | sed -n '3p'

#!/usr/bin/env bash
# Start from committed sources; leave candidates in an isolated directory for review.
set -euo pipefail
root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
work=$(mktemp -d "${TMPDIR:-/tmp}/mtj-climb.XXXXXX")
echo "NanoClimb workspace: $work" >&2
git -C "$root" archive HEAD | tar -x -C "$work"
export CARGO_TARGET_DIR="$work-target"
# Prefer explicitly configured tools. dev already has a NanoClimb build and
# a Pi adapter; its model syntax is provider:model (native nanocode uses /).
local_tools="$HOME/src/liquid-rattle"
nc=${NANOCLIMB:-nanoclimb}
if [[ -z ${NANOCLIMB:-} ]] && ! command -v "$nc" >/dev/null; then
  nc="$local_tools/.local/nanoclimb-target/debug/nanoclimb"
fi
model=${CLIMB_MODEL:-vllm/current}
if [[ -z ${NANOCLIMB_NC:-} ]] && ! command -v nanocode >/dev/null; then
  export NANOCLIMB_NC="$local_tools/scripts/pi-nanocode.rb"
fi
if [[ ${NANOCLIMB_NC:-} == */pi-nanocode.rb && $model == vllm/current ]]; then
  model=vllm:current
fi
command -v "$nc" >/dev/null || { echo "Set NANOCLIMB to the NanoClimb executable" >&2; exit 1; }
if [[ -n ${NANOCLIMB_NC:-} ]]; then
  command -v "$NANOCLIMB_NC" >/dev/null || { echo "Set NANOCLIMB_NC to a nanocode-compatible adapter" >&2; exit 1; }
fi
"$nc" init --cd "$work" --keep crates/telemetry-format/src/jsonl/write.rs \
  --eval "$root/scripts/nanoclimb-mtj-eval.sh" --eval-timeout 300 --min --unit ms \
  'Minimize median MTJ grid write time on bench_jsonl. Preserve byte-for-byte output, error handling and all metadata; no unsafe, benchmark detection, or changes to tests. Reduce hot-loop work and transient allocations without new dependencies.'
"$nc" run --cd "$work" --model "$model" --thinking low \
  --workers 1 --legs "${LEGS:-1}" --no-referee --leg-timeout "${LEG_SECONDS:-300}" --eval-timeout 300 --yes

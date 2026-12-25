#!/usr/bin/env bash
set -euo pipefail
[[ $# == 3 ]] || { echo "Usage: $0 LINUX_LEXE NODE_TREE NEW_OUTPUT_DIR" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
lexe=$1
tree=$2
out=$3
mkdir "$out"
mkdir "$out/raw"
files=()
run_lane() {
  local lane=$1 source=$2 result="$out/raw/$1.jsonl"
  "$here/isolated.sh" "$lexe" "$source" --lane "$lane" --jobs "${JOBS:-6}" --seed "${SEED:-12345}" \
    --timeout-ms "${TIMEOUT_MS:-15000}" > "$result.partial"
  mv "$result.partial" "$result"
  files+=("$result")
}
for name in surface behavior interop upstream; do run_lane "$name" "$tree"; done
if [[ -n ${WPT_PROJECT:-} ]]; then run_lane wpt "$WPT_PROJECT"; fi
if [[ -n ${TEST262_TREE:-} ]]; then run_lane test262 "$TEST262_TREE"; fi
node "$here/report.mjs" --full --out "$out/report" "${files[@]}"

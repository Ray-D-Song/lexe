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
  local lane=$1 source=$2 result="$out/raw/$3.jsonl"
  shift 3
  "$here/isolated.sh" "$lexe" "$source" --lane "$lane" --jobs "${JOBS:-6}" --seed "${SEED:-12345}" \
    --timeout-ms "${TIMEOUT_MS:-15000}" "$@" > "$result.partial"
  mv "$result.partial" "$result"
  files+=("$result")
}
for name in surface behavior interop; do run_lane "$name" "$tree" "$name"; done
# Keep unbounded producers and the 16 GiB Brotli stream out of the shared
# worker pool. The report verifies the union against the same frozen digest.
pressure="$here/regressions/pressure.txt"
# This file runs itself. A missing NODE_TEST_CONTEXT in an older runtime
# can exhaust the PID budget and spoil unrelated Node controls.
recursive=test/parallel/test-runner-todo-skip-tests.js
"$here/isolated.sh" "$lexe" "$tree" --lane upstream --list |
  grep -Fvx -e "$recursive" -f "$pressure" > "$out/ordinary-upstream.txt"
run_lane upstream "$tree" upstream --select - < "$out/ordinary-upstream.txt"
JOBS=1 run_lane upstream "$tree" self-runner --select - <<< "$recursive"
while IFS= read -r id; do
  JOBS=1 TIMEOUT_MS=30000 run_lane upstream "$tree" "pressure-${id##*/}" --select - <<< "$id"
done < "$pressure"
if [[ -n ${WPT_PROJECT:-} ]]; then run_lane wpt "$WPT_PROJECT" wpt; fi
if [[ -n ${TEST262_TREE:-} ]]; then run_lane test262 "$TEST262_TREE" test262; fi
"$here/isolated.sh" "$lexe" "$tree" --lane safety --jobs 3 > "$out/safety.jsonl"
node "$here/report.mjs" --full --out "$out/report" "${files[@]}"
node "$here/safety/review.mjs" --full "${files[@]}" > "$out/review.jsonl"
rc=0
for lane in file-effects path-effects process-lifecycle; do
  "$here/isolated.sh" "$lexe" "$tree" --lane "$lane" > "$out/$lane.log" 2>&1 || rc=1
  cat "$out/$lane.log"
done
node "$here/safety/check.mjs" "$out/safety.jsonl" "${files[@]}" || rc=1
if [[ -n ${WPT_PROJECT:-} && -n ${TEST262_TREE:-} ]]; then
  node "$here/stability/check.mjs" "${files[@]}" || rc=1
fi
exit "$rc"

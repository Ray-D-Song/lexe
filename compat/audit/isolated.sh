#!/usr/bin/env bash
# Linux release binary, read-only checkout, run.mjs options. JSONL goes to stdout.
set -euo pipefail
[[ $# -ge 2 ]] || { echo "Usage: $0 LINUX_LEXE SOURCE_TREE [options]" >&2; exit 2; }
root=$(cd "$(dirname "$0")/../.." && pwd)
lexe=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
tree=$(cd "$2" && pwd)
shift 2
[[ -x $lexe ]] || { echo "Missing Linux Lexe executable" >&2; exit 1; }
lane=upstream
stdin=()
last=
for option in "$@"; do
  if [[ $last == --lane ]]; then lane=$option; fi
  if [[ $option == --lane=* ]]; then lane=${option#--lane=}; fi
  if [[ $last == --select && $option == - || $option == --select=- ]]; then stdin=(-i); fi
  last=$option
done

sources=()
mount_source() {
  sources+=(--mount "type=bind,src=$tree/$1,dst=/upstream/$1,ro")
}
verify_tree() {
  [[ $(git -C "$tree" rev-parse HEAD) == "$1" ]] || { echo "Wrong source revision, expected $1" >&2; exit 1; }
  local status
  status=$(git -C "$tree" status --porcelain -- "$2")
  [[ -z $status ]] || { echo "Use a clean $2 tree" >&2; exit 1; }
}
case $lane in
  upstream)
    ref=$(git -C "$root" rev-parse HEAD:refs/node)
    verify_tree "$ref" test
    mount_source test
    # Optional dependencies for tests that inspect the checkout. Never expose .git.
    for p in src lib tools benchmark doc deps README.md CHANGELOG.md; do
      if [[ -e $tree/$p ]]; then mount_source "$p"; fi
    done
    ;;
  test262)
    ref=$(node -p 'require(process.argv[1]).test262' "$root/compat/audit/scope.json")
    verify_tree "$ref" test
    verify_tree "$ref" harness
    mount_source test
    mount_source harness
    ;;
  wpt)
    ref=$(node -p 'require(process.argv[1]).wpt' "$root/compat/audit/scope.json")
    [[ $(git -C "$tree/wpt" rev-parse HEAD) == "$ref" ]] || { echo "Wrong WPT source, expected $ref" >&2; exit 1; }
    mount_source bundle/js/__tests__/wpt
    for dir in FileAPI WebCryptoAPI console encoding fetch hr-time streams url webidl; do
      mount_source "wpt/$dir"
    done
    mount_source package.json
    ;;
  process-lifecycle)
    sources+=(--mount "type=bind,src=$root/compat/process-lifecycle,dst=/compat/process-lifecycle,ro")
    sources+=(--mount "type=bind,src=$root/libs/lexe_test_tls/data,dst=/libs/lexe_test_tls/data,ro")
    ;;
  surface|behavior|interop|safety|file-effects|path-effects) ;;
  *) echo "Unknown audit lane $lane" >&2; exit 2;;
esac

case "$lane" in
  process-lifecycle) set -- /compat/process-lifecycle/check.mjs /opt/lexe ;;
  file-effects) set -- /compat/audit/stability/fs.mjs /opt/lexe ;;
  path-effects) set -- /compat/audit/safety/paths.cjs /opt/lexe ;;
  *) set -- /compat/audit/run.mjs /opt/lexe --tree /upstream "$@" ;;
esac

# No writable host directory, host secrets or external network. An init process
# reaps orphaned descendants. Limit shared resources as well as per-test time.
exec docker run --rm --init ${stdin[@]+"${stdin[@]}"} --network none --cap-drop ALL --security-opt no-new-privileges \
  --user 1000:1000 --read-only --pids-limit 768 --memory 5g --cpus 6 \
  --ulimit core=0 --ulimit nofile=4096:4096 --tmpfs /tmp:rw,exec,nosuid,size=1536m \
  --mount "type=bind,src=$lexe,dst=/opt/lexe,ro" \
  ${sources[@]+"${sources[@]}"} \
  --mount "type=bind,src=$root/compat/audit,dst=/compat/audit,ro" \
  --mount "type=bind,src=$root/compat/node-upstream,dst=/compat/node-upstream,ro" \
  --workdir /tmp --entrypoint node node:24.3.0-bookworm \
  "$@"

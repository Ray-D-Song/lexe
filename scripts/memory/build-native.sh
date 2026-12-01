#!/usr/bin/env bash
# Build a symbolized Linux glibc runtime. No deployment or workload is performed.
set -euo pipefail
cd "$(dirname "$0")/../.."
unset RUSTFLAGS CFLAGS CXXFLAGS
mode="${1:-heaptrack}"
target=x86_64-unknown-linux-gnu
[[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] || { echo 'requires Linux x64' >&2; exit 1; }
export CARGO_TARGET_DIR="$PWD/target-memory-$mode"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS='-Cforce-frame-pointers=yes'
case "$mode" in
  heaptrack) toolchain=stable ;;
  asan)
    toolchain=nightly
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS+=' -Zsanitizer=address'
    export LEXE_SQLITE_SANITIZE=address
    export CC_x86_64_unknown_linux_gnu=clang
    export CXX_x86_64_unknown_linux_gnu=clang++
    ;;
  *) echo 'usage: build-native.sh [heaptrack|asan]' >&2; exit 2 ;;
esac
make js JS_MINIFY=0
cargo "+$toolchain" build --locked -p lexe --features native-heap-profile --profile diagnostics --target "$target"
output="$CARGO_TARGET_DIR/$target/diagnostics/lexe"
"$output" --version
sha256sum "$output" > "$output.sha256"
{
  git rev-parse HEAD
  git diff --stat
  rustc "+$toolchain" -vV
  printf 'mode=%s\ntarget=%s\nrustflags=%s\n' "$mode" "$target" "$CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
  printf 'coverage: Rust and QuickJS; bundled SQLite additionally instrumented for ASan; other native dependency code and addons are not asserted to be instrumented and require separate verification\n'
} > "$output.build-info.txt"
printf 'runtime: %s\n' "$output"

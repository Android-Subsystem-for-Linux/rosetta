#!/usr/bin/env bash
# cc-rs追加Rust三元组；Zig使用同一目标的简写，其他参数原样转发。
set -euo pipefail
args=()
for arg in "$@"; do
  if [[ "$arg" != --target=aarch64-unknown-linux-musl ]]; then
    args+=("$arg")
  fi
done
exec "${ZIG:-zig}" cc -target aarch64-linux-musl "${args[@]}"

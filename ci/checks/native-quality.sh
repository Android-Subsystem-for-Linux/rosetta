#!/usr/bin/env bash
# First-party native checks, including the actual Android/arm64 build branches.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
export GOMODCACHE="${GOMODCACHE:-$repo/.tools/gomodcache}"
export GOCACHE="${GOCACHE:-$repo/.tools/gocache}"
# 根 workspace 包含 shim、xta64 与各自的构建工具；a64bench 是独立的客体基准。

case "${1:-}" in
  format)
    while IFS= read -r -d '' source; do gofmt -w "$source"; done < <(rg --files -0 core -g '*.go' -g '!**/*_autogen_*.go')
    cargo fmt --all --manifest-path Cargo.toml
    cargo fmt --all --manifest-path tests/bench/a64bench/Cargo.toml
    ;;
  go)
    unformatted=$(rg --files -0 core -g '*.go' -g '!**/*_autogen_*.go' | xargs -0 gofmt -l)
    if [[ -n "$unformatted" ]]; then printf '%s\n' "$unformatted" >&2; exit 1; fi
    # Save/restore code of out-of-tree Sentry packages must match its sources.
    python3 tools/stateify/generate.py --check
    # golangci-lint 的版本固定在独立的 tools/golangci 模块，不进入产品依赖图。
    tool_dir="$repo/.tools/bin"
    go build -C tools/golangci -o "$tool_dir/golangci-lint" github.com/golangci/golangci-lint/v2/cmd/golangci-lint
    source "$repo/shim/tools/android-toolchain.sh"
    cd core
    export GOOS=android GOARCH=arm64 CGO_ENABLED=1
    export CC="$prebuilt/bin/aarch64-linux-android26-clang"
    "$tool_dir/golangci-lint" run --config "$repo/.golangci.yml" ./...
    "$tool_dir/golangci-lint" run --config "$repo/.golangci.yml" --build-tags rosetta_mobile_assets ./...
    # The CLI executes on the development host and must also be checked in that environment.
    export GOOS=$(go env GOHOSTOS) GOARCH=$(go env GOHOSTARCH) CGO_ENABLED=0
    "$tool_dir/golangci-lint" run --config "$repo/.golangci.yml" ./cmd/runsc
    go test ./cmd/runsc
    ;;
  rust)
    cargo fmt --all --manifest-path Cargo.toml --check
    cargo fmt --all --manifest-path tests/bench/a64bench/Cargo.toml --check
    cargo clippy --locked --manifest-path Cargo.toml --package shim --all-targets -- -D warnings
    source "$repo/shim/tools/android-toolchain.sh"
    export ANDROID_NDK="$ndk"
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$prebuilt/bin/aarch64-linux-android26-clang"
    export CC_aarch64_linux_android="$prebuilt/bin/aarch64-linux-android26-clang"
    export AR_aarch64_linux_android="$prebuilt/bin/llvm-ar"
    cargo clippy --locked --manifest-path Cargo.toml --package shim --target aarch64-linux-android --all-targets -- -D warnings
    # xta64 是 guest 内的 aarch64 Linux 程序；构建脚本同时验证 Box64 绑定与 CMake 接入。
    cargo clippy --locked --manifest-path Cargo.toml --package xta64 --profile xta64 --features loader --target aarch64-unknown-linux-gnu --all-targets -- -D warnings
    cargo clippy --locked --manifest-path Cargo.toml --workspace --exclude shim --exclude xta64 --all-targets -- -D warnings
    cargo clippy --locked --manifest-path tests/bench/a64bench/Cargo.toml --target aarch64-unknown-linux-musl --all-targets -- -D warnings
    ;;
  *) echo "usage: $0 {go|rust|format}" >&2; exit 2 ;;
esac

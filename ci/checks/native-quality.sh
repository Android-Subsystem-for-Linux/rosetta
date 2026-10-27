#!/usr/bin/env bash
# First-party native checks, including the actual Android/arm64 build branches.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
export GOMODCACHE="${GOMODCACHE:-$repo/.tools/gomodcache}"
export GOCACHE="${GOCACHE:-$repo/.tools/gocache}"
# 新旧引擎分别检查；a64bench 是独立的客体程序。
manifests=(a64shim/Cargo.toml shim/Cargo.toml shim/x64rt/Cargo.toml tests/bench/a64bench/Cargo.toml)

case "${1:-}" in
  format)
    while IFS= read -r -d '' source; do gofmt -w "$source"; done < <(rg --files -0 core -g '*.go' -g '!**/*_autogen_*.go')
    for manifest in "${manifests[@]}"; do cargo fmt --all --manifest-path "$manifest"; done
    ;;
  go)
    unformatted=$(rg --files -0 core -g '*.go' -g '!**/*_autogen_*.go' | xargs -0 gofmt -l)
    if [[ -n "$unformatted" ]]; then printf '%s\n' "$unformatted" >&2; exit 1; fi
    # golangci-lint 的版本固定在独立的 tools/golangci 模块，不进入产品依赖图。
    tool_dir="$repo/.tools/bin"
    go build -C tools/golangci -o "$tool_dir/golangci-lint" github.com/golangci/golangci-lint/v2/cmd/golangci-lint
    sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
    ndk_version=$(sed -n 's/^ndkVersion=//p' gradle.properties)
    prebuilt=$(find "$sdk/ndk/$ndk_version/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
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
    for manifest in "${manifests[@]}"; do cargo fmt --all --manifest-path "$manifest" --check; done
    # 宿主只编译纯译码/翻译模块与生成器；探针依赖 Android 运行时。
    cargo clippy --locked --manifest-path a64shim/Cargo.toml --workspace --exclude a64shim-probes \
      --all-targets --features a64shim/probe -- -D warnings
    cargo clippy --locked --manifest-path shim/Cargo.toml --all-targets -- -D warnings
    cargo clippy --locked --manifest-path shim/x64rt/Cargo.toml --all-targets -- -D warnings
    sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
    ndk_version=$(sed -n 's/^ndkVersion=//p' gradle.properties)
    export ANDROID_NDK="$sdk/ndk/$ndk_version"
    prebuilt=$(find "$ANDROID_NDK/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$prebuilt/bin/aarch64-linux-android26-clang"
    export CC_aarch64_linux_android="$prebuilt/bin/aarch64-linux-android26-clang"
    export AR_aarch64_linux_android="$prebuilt/bin/llvm-ar"
    cargo clippy --locked --manifest-path a64shim/Cargo.toml -p a64shim -p a64shim-probes \
      --target aarch64-linux-android --all-targets -- -D warnings
    cargo clippy --locked --manifest-path shim/Cargo.toml --target aarch64-linux-android --all-targets -- -D warnings
    cargo clippy --locked --manifest-path tests/bench/a64bench/Cargo.toml --target aarch64-unknown-linux-musl --all-targets -- -D warnings
    musl_host=$(rustc -vV | sed -n 's/^host: //p')
    musl_sysroot=$(rustc --print sysroot)
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$musl_sysroot/lib/rustlib/$musl_host/bin/rust-lld"
    export CC_aarch64_unknown_linux_musl="$repo/shim/x64rt/tools/musl-cc.sh"
    export AR_aarch64_unknown_linux_musl="zig ar"
    cargo clippy --locked --manifest-path shim/x64rt/Cargo.toml --target aarch64-unknown-linux-musl --all-targets -- -D warnings
    ;;
  *) echo "usage: $0 {go|rust|format}" >&2; exit 2 ;;
esac

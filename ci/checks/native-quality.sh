#!/usr/bin/env bash
# First-party native checks, including the actual Android/arm64 build branches.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
export GOMODCACHE="${GOMODCACHE:-$repo/.tools/gomodcache}"
export GOCACHE="${GOCACHE:-$repo/.tools/gocache}"
manifests=(a64shim/Cargo.toml a64shim/probes/Cargo.toml
  a64shim/tools/headergen/Cargo.toml a64shim/tools/uniffi-bindgen/Cargo.toml
  tests/bench/a64bench/Cargo.toml)

case "${1:-}" in
  format)
    while IFS= read -r -d '' source; do gofmt -w "$source"; done < <(rg --files -0 core -g '*.go' -g '!**/*_autogen_*.go')
    for manifest in "${manifests[@]}"; do cargo fmt --manifest-path "$manifest"; done
    ;;
  go)
    unformatted=$(rg --files -0 core -g '*.go' -g '!**/*_autogen_*.go' | xargs -0 gofmt -l)
    if [[ -n "$unformatted" ]]; then printf '%s\n' "$unformatted" >&2; exit 1; fi
    # Tool installation stays outside the product module and does not alter go.mod.
    tool_version=v2.14.0
    tool_dir="$repo/.tools/lint/golangci-lint-$tool_version"
    if [[ ! -x "$tool_dir/golangci-lint" ]]; then
      GOBIN="$tool_dir" go install "github.com/golangci/golangci-lint/v2/cmd/golangci-lint@$tool_version"
    fi
    sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
    ndk_version=$(sed -n 's/^ndkVersion=//p' gradle.properties)
    prebuilt=$(find "$sdk/ndk/$ndk_version/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
    cd core
    export GOOS=android GOARCH=arm64 CGO_ENABLED=1
    export CC="$prebuilt/bin/aarch64-linux-android26-clang"
    "$tool_dir/golangci-lint" run --config "$repo/.golangci.yml" ./...
    "$tool_dir/golangci-lint" run --config "$repo/.golangci.yml" --build-tags rosetta_mobile_assets ./...
    ;;
  rust)
    for manifest in "${manifests[@]}"; do cargo fmt --manifest-path "$manifest" --check; done
    cargo clippy --locked --manifest-path a64shim/Cargo.toml --all-targets --features probe -- -D warnings
    for manifest in a64shim/tools/headergen/Cargo.toml a64shim/tools/uniffi-bindgen/Cargo.toml; do
      cargo clippy --locked --manifest-path "$manifest" --all-targets -- -D warnings
    done
    sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
    ndk_version=$(sed -n 's/^ndkVersion=//p' gradle.properties)
    export ANDROID_NDK="$sdk/ndk/$ndk_version"
    prebuilt=$(find "$ANDROID_NDK/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$prebuilt/bin/aarch64-linux-android26-clang"
    for manifest in a64shim/Cargo.toml a64shim/probes/Cargo.toml; do
      cargo clippy --locked --manifest-path "$manifest" --target aarch64-linux-android --all-targets -- -D warnings
    done
    cargo clippy --locked --manifest-path tests/bench/a64bench/Cargo.toml --target aarch64-unknown-linux-musl --all-targets -- -D warnings
    ;;
  *) echo "usage: $0 {go|rust|format}" >&2; exit 2 ;;
esac

#!/usr/bin/env bash
# 把 a64shim 的单元测试交叉编译为 aarch64-linux-android,在一台设备上运行。
# runtime 模块只在 Android 上编译,宿主 `cargo test` 覆盖不到它的测试。
#
#   ci/checks/rust-device-tests.sh <adb 设备序列号> [测试名过滤]
#
# 测试二进制推送到设备、运行后删除;以 adb shell 用户运行,不需要 root。
set -euo pipefail

device=${1:?用法: $0 <设备> [测试名过滤]}
filter=${2:-}
repo=$(cd "$(dirname "$0")/../.." && pwd)

sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
ndk_version=$(sed -n 's/^ndkVersion=//p' "$repo/gradle.properties")
export ANDROID_NDK="$sdk/ndk/$ndk_version"
prebuilt=$(find "$ANDROID_NDK/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$prebuilt/bin/aarch64-linux-android26-clang"

# JSON 消息里的 executable 字段是测试二进制的路径;编译诊断照常打印到 stderr。
binary=$(cargo test --locked --manifest-path "$repo/a64shim/Cargo.toml" -p a64shim --features probe \
    --target aarch64-linux-android --no-run --message-format=json-render-diagnostics |
    sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -1)
[[ -n "$binary" ]] || { echo "没有生成测试二进制" >&2; exit 1; }

remote=/data/local/tmp/rosetta-rust-tests
trap 'adb -s "$device" shell rm -rf "$remote" >/dev/null 2>&1 || true' EXIT
adb -s "$device" shell mkdir -p "$remote" >/dev/null
adb -s "$device" push "$binary" "$remote/a64shim" >/dev/null 2>&1
result=$(adb -s "$device" shell "cd $remote && TMPDIR=$remote timeout 600 ./a64shim ${filter:+'$filter'} 2>&1; echo rc=\$?")
code=${result##*rc=}
echo "$result" | grep -E -- '^(test result|failures:)|FAILED$|panicked' || true
exit "$code"

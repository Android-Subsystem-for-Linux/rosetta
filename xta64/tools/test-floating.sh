#!/usr/bin/env bash
# 按 loader 的实际 glibc 编译条件验证适配器；输入根文件系统由测试工具制备。
set -euo pipefail
device=${1:?usage: test-floating.sh SERIAL REPORT_DIR CPU_MASK [--emission]}
report=${2:?usage: test-floating.sh SERIAL REPORT_DIR CPU_MASK [--emission]}
mask=${3:?usage: test-floating.sh SERIAL REPORT_DIR CPU_MASK [--emission]}
shift 3
repo=$(cd "$(dirname "$0")/../.." && pwd)
build="$repo/tests/build/xta64/box64"
rootfs="$repo/tests/build/xta64/floating-rootfs"
mkdir -p "$report" "$rootfs/lib"
cargo run --quiet --locked --manifest-path "$repo/xta64/tools/xta64-build/Cargo.toml" -- floating-test "$build" > "$report/build.log" 2>&1
cp "$build/xta64_floating_test" "$rootfs/probe"
cp "$repo/core/assets/files/xta64/lib/ld-linux-aarch64.so.1" "$rootfs/lib/"
cp "$repo/core/assets/files/xta64/lib/libc.so.6" "$rootfs/lib/"
shasum -a 256 "$rootfs/probe" "$rootfs/lib/ld-linux-aarch64.so.1" "$rootfs/lib/libc.so.6" > "$report/inputs.sha256"
bash "$repo/shim/tools/hosted-tests.sh" "$device" "$report/hosted" "$rootfs" "$mask" "$@" -- /probe

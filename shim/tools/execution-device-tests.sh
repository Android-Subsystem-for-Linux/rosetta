#!/usr/bin/env bash
# 普通 Linux A64 客户端经 Go Sentry 与 Hosted 执行端验证 /dev/shim；构建/ADB/取回复用 Hosted 工具。
set -euo pipefail
device=${1:?usage: execution-device-tests.sh SERIAL REPORT_DIR CPU_MASK}
report=${2:?usage: execution-device-tests.sh SERIAL REPORT_DIR CPU_MASK}
mask=${3:?usage: execution-device-tests.sh SERIAL REPORT_DIR CPU_MASK}
shift 3
repo=$(cd "$(dirname "$0")/../.." && pwd)
output="$repo/tests/build/execution-device/guest"
mkdir -p "$output/include" "$output/rootfs"
cargo run --quiet --locked --manifest-path "$repo/shim/tools/xta64-bindings/Cargo.toml" -- \
    header "$output/include/shim_execution.h"
zig cc -target aarch64-linux-musl -static -O2 -Wall -Wextra -Werror \
    -I "$output/include" "$repo/shim/tests/guest/execution_device.c" -o "$output/rootfs/probe"
mkdir -p "$report"
shasum -a 256 "$output/rootfs/probe" > "$report/guest.sha256"
bash "$repo/shim/tools/hosted-tests.sh" "$device" "$report" "$output/rootfs" "$mask" "$@" -- /probe

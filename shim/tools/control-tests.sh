#!/usr/bin/env bash
# 新 Rust 控制服务与现有 Go 客户端的真实 P2P/FD 验证；不安装 APK。
set -euo pipefail
device=${1:?usage: control-tests.sh SERIAL REPORT_DIR [CPU_MASK]}
report=${2:?usage: control-tests.sh SERIAL REPORT_DIR [CPU_MASK]}
mask=${3:-}
repo=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$report"
report=$(cd "$report" && pwd)
sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
ndk_version=$(sed -n 's/^ndkVersion=//p' "$repo/gradle.properties")
prebuilt=$(find "$sdk/ndk/$ndk_version/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$prebuilt/bin/aarch64-linux-android26-clang"
export CC_aarch64_linux_android="$prebuilt/bin/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$prebuilt/bin/llvm-ar"
cargo build --locked --manifest-path "$repo/shim/Cargo.toml" --target aarch64-linux-android \
    --release --example control_peer --message-format=json-render-diagnostics > "$report/build.jsonl"
peer=$(python3 -c 'import json,sys; print(next(r["executable"] for line in open(sys.argv[1]) if (r:=json.loads(line)).get("executable")))' "$report/build.jsonl")
GOOS=android GOARCH=arm64 CGO_ENABLED=1 GOFLAGS=-buildvcs=false \
    CC="$prebuilt/bin/aarch64-linux-android26-clang" \
    GOMODCACHE="$repo/.tools/gomodcache" GOCACHE="$repo/.tools/gocache" \
    go build -C "$repo/core" -o "$report/control-probe" ./cmd/control-probe
shasum -a 256 "$peer" "$report/control-probe" > "$report/binaries.sha256"
adb -s "$device" shell getprop > "$report/device-properties.txt"
remote=$(adb -s "$device" shell mktemp -d /data/local/tmp/rosetta-shim-control.XXXXXX | tr -d '\r')
[[ "$remote" == /data/local/tmp/rosetta-shim-control.* ]] || exit 1
# 可执行文件与归档已由 SHA-256 记录，报告不保留副本。
trap 'adb -s "$device" shell rm -rf "$remote" >/dev/null 2>&1 || true; rm -f "$report/control-probe"' EXIT
adb -s "$device" push "$peer" "$remote/control_peer" > "$report/peer-push.log"
adb -s "$device" push "$report/control-probe" "$remote/control-probe" > "$report/driver-push.log"
adb -s "$device" shell chmod 755 "$remote/control_peer" "$remote/control-probe"
command="'$remote/control-probe' '$remote/control_peer'"
if [[ -n "$mask" ]]; then
    [[ "$mask" =~ ^[0-9a-fA-F]+$ ]] || exit 1
    command="taskset $mask $command"
fi
set +e
adb -s "$device" shell "$command" > "$report/device.log" 2>&1
result=$?
set -e
printf '%s\n' "$result" > "$report/exit-code.txt"
cat "$report/device.log"
exit "$result"

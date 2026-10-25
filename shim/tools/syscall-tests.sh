#!/usr/bin/env bash
# 原 Go syscallThread 与新 Rust 两页服务的独立设备互通；不安装 APK。
set -euo pipefail
device=${1:?usage: syscall-tests.sh SERIAL REPORT_DIR [CPU_MASK]}
report=${2:?usage: syscall-tests.sh SERIAL REPORT_DIR [CPU_MASK]}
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
    --release --example syscall_peer --message-format=json-render-diagnostics \
    > "$report/rust-build.jsonl" 2> "$report/rust-build.log"
peer=$(python3 -c 'import json,sys; print(next(r["executable"] for line in open(sys.argv[1]) if (r:=json.loads(line)).get("executable")))' "$report/rust-build.jsonl")
python3 "$repo/shim/tools/syscall-tests/build.py" "$report/go-build" > "$report/go-build.json"
driver="$report/go-build/syscall-probe"
shasum -a 256 "$peer" "$driver" > "$report/binaries.sha256"
adb -s "$device" shell getprop > "$report/device-properties.txt"
remote=$(adb -s "$device" shell mktemp -d /data/local/tmp/rosetta-shim-syscall.XXXXXX | tr -d '\r')
[[ "$remote" == /data/local/tmp/rosetta-shim-syscall.* ]] || exit 1
# 可执行文件与归档已由 SHA-256 记录，报告不保留副本。
trap 'adb -s "$device" shell rm -rf "$remote" >/dev/null 2>&1 || true; rm -f "$driver"' EXIT
adb -s "$device" push "$peer" "$remote/syscall_peer" > "$report/peer-push.log"
adb -s "$device" push "$driver" "$remote/syscall-probe" > "$report/driver-push.log"
adb -s "$device" shell chmod 755 "$remote/syscall_peer" "$remote/syscall-probe"
command="'$remote/syscall-probe' '$remote/syscall_peer'"
if [[ -n "$mask" ]]; then
    [[ "$mask" =~ ^[0-9a-fA-F]+$ ]] || exit 1
    command="taskset $mask $command"
fi
printf '%s\n' "$command" > "$report/command.txt"
set +e
adb -s "$device" shell "$command" > "$report/device.log" 2>&1
result=$?
set -e
printf '%s\n' "$result" > "$report/exit-code.txt"
cat "$report/device.log"
exit "$result"

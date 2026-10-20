#!/usr/bin/env bash
# 新 shim 的独立机器码执行验证；不安装 APK，不启动容器。
set -euo pipefail
device=${1:?usage: device-tests.sh SERIAL REPORT_DIR [CPU_MASK]}
report=${2:?usage: device-tests.sh SERIAL REPORT_DIR [CPU_MASK]}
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
cargo test --locked --manifest-path "$repo/shim/Cargo.toml" --target aarch64-linux-android \
    --lib --no-run --message-format=json-render-diagnostics > "$report/build.jsonl"
binary=$(python3 -c 'import json,sys; print(next(r["executable"] for line in open(sys.argv[1]) if (r:=json.loads(line)).get("executable")))' "$report/build.jsonl")
shasum -a 256 "$binary" > "$report/binary.sha256"
adb -s "$device" shell getprop > "$report/device-properties.txt"
remote=$(adb -s "$device" shell mktemp -d /data/local/tmp/rosetta-shim-tests.XXXXXX | tr -d '\r')
[[ "$remote" == /data/local/tmp/rosetta-shim-tests.* ]] || exit 1
trap 'adb -s "$device" shell rm -rf "$remote" >/dev/null 2>&1 || true' EXIT
adb -s "$device" push "$binary" "$remote/tests" > "$report/push.log"
command="'$remote/tests' --test-threads=1 --nocapture"
if [[ -n "$mask" ]]; then
    [[ "$mask" =~ ^[0-9a-fA-F]+$ ]] || exit 1
    command="taskset $mask $command"
fi
set +e
adb -s "$device" shell "SHIM_EMIT_DIR='$remote/emission' $command" > "$report/device.log" 2>&1
result=$?
set -e
printf '%s\n' "$result" > "$report/exit-code.txt"
adb -s "$device" pull "$remote/emission" "$report/emission" > "$report/pull.log" 2>&1
python3 "$repo/shim/tools/inspect-emission.py" "$report/emission" "$prebuilt/bin"
cat "$report/device.log"
exit "$result"

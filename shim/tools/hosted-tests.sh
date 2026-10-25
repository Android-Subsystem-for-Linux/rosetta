#!/usr/bin/env bash
# Go Sentry/appfs + 新 Rust Executor，正常 rootfs/ELF 路径；不安装 APK。
set -euo pipefail
device=${1:?usage: hosted-tests.sh SERIAL REPORT_DIR ROOTFS_DIR [CPU_MASK] -- /guest/program [args]}
report=${2:?usage: hosted-tests.sh SERIAL REPORT_DIR ROOTFS_DIR [CPU_MASK] -- /guest/program [args]}
rootfs=${3:?usage: hosted-tests.sh SERIAL REPORT_DIR ROOTFS_DIR [CPU_MASK] -- /guest/program [args]}
shift 3
mask=
if [[ "${1:-}" != -- ]]; then mask=${1:?missing --}; shift; fi
[[ "${1:-}" == -- ]] || exit 2
shift
[[ $# -gt 0 && -d "$rootfs" ]] || exit 2
if [[ -n "$mask" ]]; then [[ "$mask" =~ ^[0-9a-fA-F]+$ ]] || exit 2; fi
repo=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$report"
report=$(cd "$report" && pwd)
rootfs=$(cd "$rootfs" && pwd)
# 只传归档，不让 adb push 尝试逐个创建 applet/绝对路径符号链接。
# ustar 保留文件模式与链接本身；禁用 macOS 的 AppleDouble 元数据载荷。
COPYFILE_DISABLE=1 tar --format=ustar -C "$rootfs" -cpf "$report/rootfs.tar" . \
    > "$report/rootfs-pack.log" 2>&1
shasum -a 256 "$report/rootfs.tar" > "$report/rootfs.sha256"
sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
ndk_version=$(sed -n 's/^ndkVersion=//p' "$repo/gradle.properties")
prebuilt=$(find "$sdk/ndk/$ndk_version/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$prebuilt/bin/aarch64-linux-android26-clang"
export CC_aarch64_linux_android="$prebuilt/bin/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$prebuilt/bin/llvm-ar"
cargo build --locked --manifest-path "$repo/shim/Cargo.toml" --target aarch64-linux-android \
    --release --example hosted_peer --message-format=json-render-diagnostics \
    > "$report/rust-build.jsonl" 2> "$report/rust-build.log"
peer=$(python3 -c 'import json,sys; print(next(r["executable"] for line in open(sys.argv[1]) if (r:=json.loads(line)).get("executable")))' "$report/rust-build.jsonl")
python3 "$repo/shim/tools/hosted-tests/build.py" "$report/go-build" > "$report/go-build-summary.json"
driver="$report/go-build/hosted-probe"
shasum -a 256 "$peer" "$driver" > "$report/binaries.sha256"
adb -s "$device" shell getprop > "$report/device-properties.txt"
remote=$(adb -s "$device" shell mktemp -d /data/local/tmp/rosetta-shim-hosted.XXXXXX | tr -d '\r')
[[ "$remote" == /data/local/tmp/rosetta-shim-hosted.* ]] || exit 1
# 可执行文件与归档已由 SHA-256 记录，报告不保留副本。
trap 'adb -s "$device" shell rm -rf "$remote" >/dev/null 2>&1 || true; rm -f "$driver" "$report/rootfs.tar"' EXIT
adb -s "$device" push "$peer" "$remote/hosted_peer" > "$report/peer-push.log"
adb -s "$device" push "$driver" "$remote/hosted-probe" > "$report/driver-push.log"
adb -s "$device" push "$report/rootfs.tar" "$remote/rootfs.tar" > "$report/rootfs-push.log" 2>&1
adb -s "$device" shell mkdir -p "$remote/data" "$remote/rootfs" > "$report/rootfs-unpack.log" 2>&1
adb -s "$device" shell tar -xpf "$remote/rootfs.tar" -C "$remote/rootfs" >> "$report/rootfs-unpack.log" 2>&1
adb -s "$device" shell chmod 755 "$remote/hosted_peer" "$remote/hosted-probe"
command=("$remote/hosted-probe" -peer "$remote/hosted_peer" -rootfs "$remote/rootfs"
    -data-dir "$remote/data" -result "$remote/result.json" -log "$remote/hosted.log"
    -stdout "$remote/guest.stdout" -stderr "$remote/guest.stderr" -- "$@")
if [[ -n "$mask" ]]; then command=(taskset "$mask" "${command[@]}"); fi
encoded=$(python3 -c 'import shlex,sys; print(shlex.join(sys.argv[1:]))' "${command[@]}")
printf '%s\n' "$encoded" > "$report/command.txt"
set +e
adb -s "$device" shell "$encoded" > "$report/adb.stdout" 2> "$report/adb.stderr"
result=$?
set -e
printf '%s\n' "$result" > "$report/exit-code.txt"
for file in result.json hosted.log guest.stdout guest.stderr; do
    adb -s "$device" pull "$remote/$file" "$report/$file" >> "$report/pull.log" 2>&1 || true
done
if [[ -f "$report/hosted.log" ]]; then cat "$report/hosted.log"; fi
if [[ -f "$report/result.json" ]]; then cat "$report/result.json"; fi
exit "$result"

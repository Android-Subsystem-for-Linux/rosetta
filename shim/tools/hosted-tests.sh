#!/usr/bin/env bash
# Go Sentry/decorfs + 新 Rust Executor，正常 rootfs/ELF 路径；不安装 APK。
set -euo pipefail
device=${1:?usage: hosted-tests.sh SERIAL REPORT_DIR ROOTFS_DIR [CPU_MASK] [--remote-dir PATH] [--timeout DURATION] [--checkpoint DURATION] [--env NAME=VALUE ...] -- /guest/program [args]}
report=${2:?usage: hosted-tests.sh SERIAL REPORT_DIR ROOTFS_DIR [CPU_MASK] [--remote-dir PATH] [--timeout DURATION] [--env NAME=VALUE ...] -- /guest/program [args]}
rootfs=${3:?usage: hosted-tests.sh SERIAL REPORT_DIR ROOTFS_DIR [CPU_MASK] [--env NAME=VALUE ...] -- /guest/program [args]}
shift 3
mask=
environment=()
remote_path=
capture_emission=0
timeout=
checkpoint_after=
if [[ "${1:-}" != -- && "${1:-}" != --env && "${1:-}" != --remote-dir && "${1:-}" != --emission && "${1:-}" != --timeout && "${1:-}" != --checkpoint ]]; then mask=${1:?missing --}; shift; fi
while [[ $# -gt 0 ]]; do
    case "$1" in
        --env)
            value=${2:?--env requires NAME=VALUE}
            [[ "$value" =~ ^[A-Za-z_][A-Za-z0-9_]*= ]] || exit 2
            environment+=("$value")
            shift 2
            ;;
        --remote-dir)
            remote_path=${2:?--remote-dir requires a device path}
            shift 2
            ;;
        --emission)
            capture_emission=1
            shift
            ;;
        --timeout)
            timeout=${2:?--timeout requires a Go duration}
            [[ "$timeout" =~ ^[0-9]+(ms|s|m|h)$ ]] || exit 2
            shift 2
            ;;
        --checkpoint)
            checkpoint_after=${2:?--checkpoint requires a Go duration}
            [[ "$checkpoint_after" =~ ^[0-9]+(ms|s|m|h)$ ]] || exit 2
            shift 2
            ;;
        *) break ;;
    esac
done
if [[ -n "$mask" ]]; then [[ "$mask" =~ ^[0-9a-fA-F]+$ ]] || exit 2; fi
[[ "${1:-}" == -- ]] || exit 2
shift
[[ $# -gt 0 && -d "$rootfs" ]] || exit 2
if [[ -n "$mask" ]]; then [[ "$mask" =~ ^[0-9a-fA-F]+$ ]] || exit 2; fi
source "$(dirname "$0")/android-toolchain.sh"
source "$repo/shim/tools/emission.sh"

mkdir -p "$report"
report=$(cd "$report" && pwd)
rootfs=$(cd "$rootfs" && pwd)
# 只传归档，不让 adb push 尝试逐个创建 applet/绝对路径符号链接。
# ustar 保留文件模式与链接本身；禁用 macOS 的 AppleDouble 元数据载荷。
COPYFILE_DISABLE=1 tar --format=ustar -C "$rootfs" -cpf "$report/rootfs.tar" . \
    > "$report/rootfs-pack.log" 2>&1
shasum -a 256 "$report/rootfs.tar" > "$report/rootfs.sha256"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$prebuilt/bin/aarch64-linux-android26-clang"
export CC_aarch64_linux_android="$prebuilt/bin/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$prebuilt/bin/llvm-ar"
build_features=()
if [[ $capture_emission == 1 ]]; then build_features=(--features emission); fi
cargo build --locked --manifest-path "$repo/shim/Cargo.toml" --target aarch64-linux-android \
    --release --example hosted_peer ${build_features[@]+"${build_features[@]}"} --message-format=json-render-diagnostics \
    > "$report/rust-build.jsonl" 2> "$report/rust-build.log"
peer=$(python3 -c 'import json,sys; print(next(r["executable"] for line in open(sys.argv[1]) if (r:=json.loads(line)).get("executable")))' "$report/rust-build.jsonl")
python3 "$repo/shim/tools/hosted-tests/build.py" "$report/go-build" > "$report/go-build-summary.json"
driver="$report/go-build/hosted-probe"
shasum -a 256 "$peer" "$driver" > "$report/binaries.sha256"
adb -s "$device" shell getprop > "$report/device-properties.txt"
cleanup_remote=1
if [[ -n "$remote_path" ]]; then
    [[ "$remote_path" == /data/local/tmp/rosetta-shim-hosted.* ]] || exit 2
    remote=$remote_path
    cleanup_remote=0
    adb -s "$device" shell mkdir -p "$remote" > "$report/remote.log" 2>&1
else
    remote=$(adb -s "$device" shell mktemp -d /data/local/tmp/rosetta-shim-hosted.XXXXXX | tr -d '\r')
    [[ "$remote" == /data/local/tmp/rosetta-shim-hosted.* ]] || exit 1
fi
# 可执行文件与归档已由 SHA-256 记录，报告不保留副本；显式复用目录由调用方回收。
trap 'if [[ $cleanup_remote == 1 ]]; then adb -s "$device" shell rm -rf "$remote" >/dev/null 2>&1 || true; fi; rm -f "$driver" "$report/rootfs.tar"' EXIT
adb -s "$device" push "$peer" "$remote/hosted_peer" > "$report/peer-push.log"
adb -s "$device" push "$driver" "$remote/hosted-probe" > "$report/driver-push.log"
adb -s "$device" push "$report/rootfs.tar" "$remote/rootfs.tar" > "$report/rootfs-push.log" 2>&1
adb -s "$device" shell mkdir -p "$remote/data" "$remote/rootfs" > "$report/rootfs-unpack.log" 2>&1
adb -s "$device" shell tar -xpf "$remote/rootfs.tar" -C "$remote/rootfs" >> "$report/rootfs-unpack.log" 2>&1
adb -s "$device" shell chmod 755 "$remote/hosted_peer" "$remote/hosted-probe"
if [[ $capture_emission == 1 ]]; then environment+=("SHIM_EMIT_DIR=$remote/emission"); fi
# phase NAME FILE_PREFIX [driver options]: one driver process; restore runs in
# a second process so that the checkpoint image is the only carried state.
phase() {
    local name=$1 prefix=$2
    shift 2
    local command=("$remote/hosted-probe" -peer "$remote/hosted_peer" -rootfs "$remote/rootfs"
        -data-dir "$remote/data" -result "$remote/${prefix}result.json" -log "$remote/${prefix}hosted.log"
        -stdout "$remote/${prefix}guest.stdout" -stderr "$remote/${prefix}guest.stderr" "$@")
    for value in ${environment[@]+"${environment[@]}"}; do
        command+=(-env "$value")
    done
    if [[ -n "$timeout" ]]; then command+=(-timeout "$timeout"); fi
    command+=(-- "${guest[@]}")
    if [[ -n "$mask" ]]; then command=(taskset "$mask" "${command[@]}"); fi
    if [[ ${#environment[@]} -gt 0 ]]; then command=(env "${environment[@]}" "${command[@]}"); fi
    local encoded
    encoded=$(python3 -c 'import shlex,sys; print(shlex.join(sys.argv[1:]))' "${command[@]}")
    printf '%s\n' "$encoded" > "$report/${prefix}command.txt"
    set +e
    adb -s "$device" shell "$encoded" > "$report/${prefix}adb.stdout" 2> "$report/${prefix}adb.stderr"
    result=$?
    set -e
    printf '%s\n' "$result" > "$report/${prefix}exit-code.txt"
    for file in result.json hosted.log guest.stdout guest.stderr; do
        adb -s "$device" pull "$remote/${prefix}$file" "$report/${prefix}$file" >> "$report/pull.log" 2>&1 || true
    done
    echo "$name exit=$result" >> "$report/phases.txt"
}
guest=("$@")
if [[ -n "$checkpoint_after" ]]; then
    phase checkpoint "" -checkpoint "$remote/checkpoint" -checkpoint-after "$checkpoint_after"
    if [[ $result == 0 ]]; then phase restore restore- -restore "$remote/checkpoint"; fi
else
    phase run ""
fi
if [[ $capture_emission == 1 ]]; then retrieve_emission "$device" "$remote" "$report"; fi
for prefix in "" restore-; do
    if [[ -f "$report/${prefix}hosted.log" ]]; then cat "$report/${prefix}hosted.log"; fi
    if [[ -f "$report/${prefix}result.json" ]]; then cat "$report/${prefix}result.json"; fi
done
exit "$result"

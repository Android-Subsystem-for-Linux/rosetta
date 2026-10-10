#!/usr/bin/env bash
# 在 4 KiB arm64 Android 设备上运行固定 release 的 syscall 测试件。
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
device=${RUNSC_DEVICE:-emulator-5554}
arch=${TEST_ARCH:-arm64}
case "$arch" in arm64|x86_64) ;; *) echo "未知架构: $arch" >&2; exit 2 ;; esac
out="$repo/tests/build/upstream/$arch"
export TEST_RESULT_DIR=${TEST_RESULT_DIR:-$out/runs/$(date +%Y%m%d-%H%M%S)}
bin_dir=${TEST_BIN_DIR:-$out/bin}
staging="/data/local/tmp/rosetta-upstream/$arch/rootfs"
root="/data/user/0/com.github.rosetta.app/files/upstream-rootfs-$arch"
bundle_root="/data/local/tmp/rosetta-upstream/$arch/bundles"
local_bin="$repo/tests/build/runsc"
remote_bin=/data/local/tmp/runsc

page_size=$(adb -s "$device" shell getconf PAGE_SIZE 2>/dev/null | tr -d '\r') || page_size=
case "$page_size" in
    4096|16384|65536) ;;
    *) page_size=$(adb -s "$device" shell cat /proc/self/smaps | awk '/^KernelPageSize:/ {print $2 * 1024; exit}') ;;
esac
[[ "$page_size" == 4096 ]] || {
    echo "只验收 4 KiB 页设备" >&2; exit 2;
}
[[ -f "$local_bin" && -d "$bin_dir" ]] || {
    echo "缺少 runsc 或上游测试件；先构建 core/cmd/runsc 和 fetch_build.sh" >&2; exit 2;
}

if [[ -n ${TARGETS:-} ]]; then
    read -r -a targets <<< "$TARGETS"
else
    targets=()
    for file in "$bin_dir"/*_test; do
        [[ -f "$file" ]] || continue
        targets+=("$(basename "$file")")
    done
fi
if [[ ${#targets[@]} -eq 0 ]]; then
    echo "没有测试目标" >&2; exit 2
fi

adb -s "$device" shell "mkdir -p $staging/bin $staging/lib/aarch64-linux-gnu $staging/lib/x86_64-linux-gnu $staging/lib64 $bundle_root"
adb -s "$device" shell run-as com.github.rosetta.app mkdir -p \
    "files/upstream-rootfs-$arch/bin" "files/upstream-rootfs-$arch/lib/aarch64-linux-gnu" \
    "files/upstream-rootfs-$arch/lib/x86_64-linux-gnu" "files/upstream-rootfs-$arch/lib64" \
    "files/upstream-rootfs-$arch/out" "files/upstream-rootfs-$arch/tmp" \
    "files/upstream-rootfs-$arch/proc" "files/upstream-rootfs-$arch/sys" "files/upstream-rootfs-$arch/dev"
adb -s "$device" push "$local_bin" "$remote_bin" >/dev/null 2>&1
adb -s "$device" shell "chmod 755 $remote_bin"
for file in "$out"/lib/* "$out"/lib/aarch64-linux-gnu/* "$out"/lib/x86_64-linux-gnu/* "$out"/lib64/*; do
    [[ -f "$file" ]] || continue
    if [[ "$file" == */lib64/* ]]; then
        dest="lib64/$(basename "$file")"
    elif [[ "$file" == */x86_64-linux-gnu/* ]]; then
        dest="lib/x86_64-linux-gnu/$(basename "$file")"
    elif [[ "$file" == */aarch64-linux-gnu/* ]]; then
        dest="lib/aarch64-linux-gnu/$(basename "$file")"
    else
        dest="lib/$(basename "$file")"
    fi
    adb -s "$device" push "$file" "$staging/$dest" >/dev/null 2>&1
    adb -s "$device" shell run-as com.github.rosetta.app cp "$staging/$dest" "files/upstream-rootfs-$arch/$dest"
done
RUNSC_DEVICE="$device" TEST_ARCH="$arch" "$repo/tests/upstream/prepare_rootfs.sh"

exec python3 "$repo/tests/upstream/case_config.py" --run "${targets[@]}"

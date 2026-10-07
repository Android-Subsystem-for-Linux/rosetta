#!/usr/bin/env bash
# 在 4 KiB arm64 Android 设备上运行固定 release 的 syscall 测试件。
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
device=${RUNSC_DEVICE:-emulator-5554}
arch=${TEST_ARCH:-arm64}
case "$arch" in arm64|x86_64) ;; *) echo "未知架构: $arch" >&2; exit 2 ;; esac
timeout_sec=${TEST_TIMEOUT:-600}
jobs_limit=${JOBS:-2}
out="$repo/tests/build/upstream/$arch"
result_out=${TEST_RESULT_DIR:-$out}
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
TEST_ARCH="$arch" "$repo/tests/upstream/prepare_rootfs.sh"

mkdir -p "$result_out/logs" "$result_out/results" "$result_out/bundles"
pass=0
fail=0
runid=$(date +%s)
run_one() {
    local target="$1" test_bin id args local_bundle log rc
    test_bin="$bin_dir/$target"
    if [[ ! -f "$test_bin" ]]; then
        echo "FAIL $target: 缺少测试件" > "$result_out/results/$target"
        return
    fi
    adb -s "$device" push "$test_bin" "$staging/bin/$target" >/dev/null 2>&1
    adb -s "$device" shell run-as com.github.rosetta.app cp \
        "$staging/bin/$target" "files/upstream-rootfs-$arch/bin/$target"
    adb -s "$device" shell run-as com.github.rosetta.app chmod 755 "files/upstream-rootfs-$arch/bin/$target"
    id="baseline-$arch-${target//_/-}-$runid"
    args="[\"/bin/$target\"]"
    if [[ -n ${GTEST_FILTER:-} ]]; then
        args="[\"/bin/$target\",\"--gtest_filter=$GTEST_FILTER\"]"
    fi
    extra_env=
    if [[ -n ${TEST_BOX64_DYNAREC:-} ]]; then
        extra_env=", \"BOX64_DYNAREC=$TEST_BOX64_DYNAREC\""
    fi
    if [[ -n ${TEST_BOX64_DYNACACHE:-} ]]; then
        extra_env+=", \"BOX64_DYNACACHE=$TEST_BOX64_DYNACACHE\""
    fi
    if [[ -n ${TEST_BOX64_LOG:-} ]]; then
        extra_env+=", \"BOX64_LOG=$TEST_BOX64_LOG\""
    fi
    if [[ -n ${TEST_BOX64_DYNAREC_LOG:-} ]]; then
        extra_env+=", \"BOX64_DYNAREC_LOG=$TEST_BOX64_DYNAREC_LOG\""
    fi
    local_bundle="$result_out/bundles/$id"
    mkdir -p "$local_bundle"
    cat > "$local_bundle/config.json" <<EOF
{
  "ociVersion": "1.0.2",
  "process": {
    "args": $args,
    "env": ["TEST_ON_GVISOR=systrap", "GVISOR_NETWORK=none", "GVISOR_RUNTIME=runsc",
            "IOURING_ENABLED=FALSE", "GVISOR_SAVE_TEST=FALSE", "TEST_TMPDIR=/tmp",
            "RUNFILES_DIR=/", "TEST_SRCDIR=/", "TEST_WORKSPACE=_main",
            "GVISOR_PLATFORM_SUPPORT=32BIT:FALSE,ALIGNMENT_CHECK:FALSE,MULTIPROCESS:TRUE,INT3:FALSE,VSYSCALL:FALSE"$extra_env],
    "cwd": "/"
  },
  "root": {"path": "$root"},
  "hostname": "rosetta",
  "mounts": [
    {"destination": "/proc", "type": "proc"},
    {"destination": "/sys", "type": "sysfs"},
    {"destination": "/tmp", "type": "tmpfs"},
    {"destination": "/dev", "type": "devtmpfs"},
    {"destination": "/dev/pts", "type": "devpts"},
    {"destination": "/dev/shm", "type": "tmpfs"},
    {"destination": "/dev/mqueue", "type": "mqueue"}
  ]
}
EOF
    adb -s "$device" shell "mkdir -p $bundle_root/$id"
    python3 "$repo/tests/upstream/case_config.py" "$target" "$local_bundle/config.json"
    adb -s "$device" push "$local_bundle/config.json" "$bundle_root/$id/config.json" >/dev/null 2>&1
    log="$result_out/logs/$target.log"
    if adb -s "$device" shell timeout "$timeout_sec" "$remote_bin" \
        -platform rosetta -network none run --bundle "$bundle_root/$id" "$id" >"$log" 2>&1; then
        echo "PASS $target" > "$result_out/results/$target"
    else
        rc=$?
        if [[ "$rc" -eq 124 || "$rc" -eq 137 ]]; then
            adb -s "$device" shell timeout 30 "$remote_bin" \
                -platform rosetta kill --all "$id" 9 >>"$log" 2>&1 || true
            adb -s "$device" shell timeout 30 "$remote_bin" \
                -platform rosetta delete "$id" >>"$log" 2>&1 || true
        fi
        echo "FAIL $target rc=$rc" > "$result_out/results/$target"
    fi
}
for target in "${targets[@]}"; do
    while [[ $(jobs -rp | wc -l) -ge "$jobs_limit" ]]; do sleep 0.1; done
    rm -f "$result_out/results/$target"
    run_one "$target" &
done
wait
for target in "${targets[@]}"; do
    result="$(cat "$result_out/results/$target" 2>/dev/null || echo "FAIL $target: 未产生结果")"
    echo "$result"
    case "$result" in
        PASS*) pass=$((pass+1));;
        *) fail=$((fail+1));;
    esac
done
echo "$arch 4 KiB: pass=$pass fail=$fail total=${#targets[@]}"
[[ "$fail" -eq 0 ]]

# shellcheck shell=bash
# SHIM_EMIT_DIR 发射物的取回：设备上打成一个 gzip 包再拉取，报告只保留原始字节。
# 逐条反汇编在本机临时目录展开，检查结束即删除；结论写入 emission-inspection.json。

# retrieve_emission SERIAL REMOTE_DIR REPORT_DIR [LLVM_BIN]
retrieve_emission() {
    local device=$1 remote=$2 report=$3 llvm=${4:-}
    adb -s "$device" shell "tar -czf '$remote/emission.tar.gz' -C '$remote/emission' ." \
        > "$report/pull.log" 2>&1
    adb -s "$device" pull "$remote/emission.tar.gz" "$report/emission.tar.gz" \
        >> "$report/pull.log" 2>&1
    [[ -n "$llvm" ]] || return 0
    local inspect scratch
    inspect="$(dirname "${BASH_SOURCE[0]}")/inspect-emission.py"
    scratch=$(mktemp -d "${TMPDIR:-/tmp}/shim-emission.XXXXXX")
    (
        trap 'rm -rf "$scratch"' EXIT
        tar -xzf "$report/emission.tar.gz" -C "$scratch"
        python3 "$inspect" "$scratch" "$llvm"
        cp "$scratch/inspection.json" "$report/emission-inspection.json"
    )
}

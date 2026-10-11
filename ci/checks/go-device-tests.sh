#!/usr/bin/env bash
# 把 core 的 Go 测试交叉编译为 android/arm64,在一台设备上逐个运行。
# 大部分包依赖 linux/android 的 gVisor 代码,宿主 macOS 无法直接 go test。
#
#   ci/checks/go-device-tests.sh <adb 设备序列号> [go test -run 正则]
#
# GO_TEST_ROOT=1 时经 `su 0` 运行(需要 userdebug 设备)。boot 包里经 gofer
# 建目录的测试会把属主 chown 成容器 root,以 shell 用户运行时宿主拒绝。
#
# 只运行默认(go:embed)资源后端:rosetta_mobile_assets 后端要求 APK 进程里的
# JVM,adb shell 中无法运行,它由 golangci-lint 做编译检查、由 APK 实测验证。
# 测试二进制逐个推送、运行、删除,避免占满设备空间。
set -euo pipefail

device=${1:?用法: $0 <设备> [-run 正则]}
filter=${2:-}
runner=""
[[ "${GO_TEST_ROOT:-0}" == 1 ]] && runner="su 0 env"
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo/core"

sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
ndk_version=$(sed -n 's/^ndkVersion=//p' "$repo/gradle.properties")
prebuilt=$(find "$sdk/ndk/$ndk_version/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
export GOMODCACHE="${GOMODCACHE:-$repo/.tools/gomodcache}"
export GOCACHE="${GOCACHE:-$repo/.tools/gocache}"
export GOOS=android GOARCH=arm64 CGO_ENABLED=1 GOFLAGS=-buildvcs=false
export CC="$prebuilt/bin/aarch64-linux-android26-clang"

out=$(mktemp -d)
remote=/data/local/tmp/rosetta-go-tests
trap 'rm -rf "$out"; adb -s "$device" shell $runner rm -rf "$remote" >/dev/null 2>&1 || true' EXIT

packages=()
while IFS= read -r line; do
    [[ -n "$line" ]] && packages+=("$line")
done < <(go list -f '{{if or .TestGoFiles .XTestGoFiles}}{{.ImportPath}}{{end}}' ./...)

failed=0
for package in "${packages[@]}"; do
    name=$(echo "$package" | sed 's|.*/core/||; s|/|_|g')
    if ! go test -c -o "$out/$name.test" "$package" >"$out/$name.log" 2>&1; then
        echo "BUILD FAIL $name"
        sed 's/^/    /' "$out/$name.log"
        failed=1
    fi
done

adb -s "$device" shell mkdir -p "$remote" >/dev/null
for binary in "$out"/*.test; do
    [[ -f "$binary" ]] || continue # 当前平台下没有测试文件时不产生二进制
    name=$(basename "$binary")
    adb -s "$device" push "$binary" "$remote/$name" >/dev/null 2>&1
    result=$(adb -s "$device" shell "cd $remote && $runner TMPDIR=$remote timeout 600 ./$name -test.count=1 ${filter:+-test.run '$filter'} 2>&1; echo rc=\$?")
    adb -s "$device" shell rm -f "$remote/$name" >/dev/null
    code=${result##*rc=}
    if [[ "$code" == 0 ]]; then
        echo "ok   $name"
    else
        echo "FAIL $name (rc=$code)"
        # 没有匹配行时只打印末尾输出;grep 的退出码不能结束整个脚本。
        echo "$result" | grep -E -- '^(--- FAIL|panic:)|_test\.go:[0-9]+:' | sed 's/^/    /' ||
            echo "$result" | tail -15 | sed 's/^/    /'
        failed=1
    fi
done
exit "$failed"

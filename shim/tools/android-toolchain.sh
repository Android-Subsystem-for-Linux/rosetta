#!/usr/bin/env bash
# Android SDK/NDK 定位的公共实现：仓库脚本 source 本文件，不各自复制解析逻辑。
# 设置 repo、sdk、ndk、ndk_version、prebuilt；调用方的 ANDROID_SDK_ROOT、
# ANDROID_HOME 或 ANDROID_NDK_ROOT 优先。
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
if [[ -n ${ANDROID_NDK_ROOT:-} ]]; then
    ndk=$ANDROID_NDK_ROOT
    ndk_version=$(sed -n 's/^ndkVersion=//p' "$repo/gradle.properties" | tail -n 1)
    sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$(dirname "$(dirname "$ndk")")}}
else
    sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}
    if [[ -z $sdk ]]; then
        sdk=$(sed -n 's/^sdk\.dir=//p' "$repo/local.properties" 2>/dev/null | tail -n 1)
    fi
    sdk=${sdk:-$HOME/Library/Android/sdk}
    ndk_version=$(sed -n 's/^ndkVersion=//p' "$repo/gradle.properties" | tail -n 1)
    ndk=$sdk/ndk/$ndk_version
fi
prebuilt=
for candidate in "$ndk"/toolchains/llvm/prebuilt/*/; do
    if [[ -d $candidate ]]; then
        prebuilt=${candidate%/}
        break
    fi
done
if [[ -z $prebuilt ]]; then
    echo "缺少 Android NDK：$ndk" >&2
    return 1 2>/dev/null || exit 2
fi

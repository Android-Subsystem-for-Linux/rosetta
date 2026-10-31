#!/usr/bin/env bash
# 用已安装的标准 NDK 构建无 libc 的客体指令探针。
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
sdk=$(sed -n 's/^sdk.dir=//p' "$repo/local.properties" | tail -n 1)
version=$(sed -n 's/^ndkVersion=//p' "$repo/gradle.properties" | tail -n 1)
ndk=${ANDROID_NDK_ROOT:-$sdk/ndk/$version}
out="$repo/tests/build/probes/arm64/bin"
mkdir -p "$out"

clang=
for candidate in "$ndk"/toolchains/llvm/prebuilt/*/bin/aarch64-linux-android26-clang; do
    if [[ -x "$candidate" ]]; then clang="$candidate"; break; fi
done
[[ -n "$clang" ]] || { echo "缺少 Android NDK arm64 编译器" >&2; exit 2; }

for name in exclusive_linear exclusive_branch x18_guest x18_memory_guest ld2_post_guest cache_maintenance_guest literal_guest jit_coherence_guest; do
    "$clang" -nostdlib -static -Wl,-e,_start -Wl,--no-dynamic-linker \
        -o "$out/${name}_test" "$repo/tests/upstream/${name}.S"
done
echo "客体指令探针: $out"

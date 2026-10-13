#!/usr/bin/env bash
# 在开发机构建原版 Linux ARM64 Box64；不修改官方子模块或运行时资源来源。
# 参数：官方子模块、模块 build 工作目录、x64loader 资源输出目录。
set -euo pipefail
[[ $# == 3 ]] || { echo "usage: $0 source build-directory output-directory" >&2; exit 2; }
source_dir=$(cd "$1" && pwd)
mkdir -p "$2" "$3"
build_dir=$(cd "$2" && pwd)
out=$(cd "$3" && pwd)
script_dir=$(cd "$(dirname "$0")" && pwd)
revision=$(git -C "$source_dir" rev-parse HEAD)
recipe=$(shasum -a 256 "$script_dir/Dockerfile" | cut -d ' ' -f 1)
image="rosetta-box64-builder:${recipe:0:16}"

if [[ -n $(git -C "$source_dir" status --porcelain) ]]; then
  echo "Box64 子模块必须保持官方原样" >&2
  exit 1
fi

# 上游会在源码树生成 wrapper 和 git_head.h，只在 build 下的副本中执行。
if [[ ! -f "$build_dir/source/.git/HEAD" ]] || \
   [[ $(git -C "$build_dir/source" rev-parse HEAD) != "$revision" ]]; then
  rm -rf "$build_dir/source"
  git clone --no-hardlinks --single-branch --no-checkout "$source_dir" "$build_dir/source"
  git -C "$build_dir/source" checkout --detach "$revision"
fi
if [[ ! -f "$build_dir/recipe" ]] || [[ $(cat "$build_dir/recipe") != "$recipe" ]]; then
  rm -rf "$build_dir/source/build"
fi

docker build --platform linux/arm64 -t "$image" "$script_dir"
docker run --rm --platform linux/arm64 --network none \
  --user "$(id -u):$(id -g)" -v "$build_dir:/work" "$image" sh -eu -c '
    cmake -S /work/source -B /work/source/build -G Ninja \
      -DCMAKE_BUILD_TYPE=Release -DARM64=ON -DBOX32=OFF -DNO_LIB_INSTALL=ON \
      "-DCMAKE_EXE_LINKER_FLAGS=-Wl,--dynamic-linker=/sys/kernel/x64loader/lib/ld-linux-aarch64.so.1,--disable-new-dtags,-rpath,/sys/kernel/x64loader/lib"
    cmake --build /work/source/build --target box64 --parallel 2
    cp /work/source/build/box64 /work/box64
    { cc --version | head -1; cmake --version | head -1; } > /work/toolchain
  '
printf '%s\n' "$recipe" > "$build_dir/recipe"

mkdir -p "$out/lib" "$out/licenses"
cp "$build_dir/box64" "$out/box64"
cp "$source_dir/system/box64.box64rc" "$out/lib/box64rc"
cp "$source_dir/LICENSE" "$out/licenses/box64"
libs=$(sed -n '/^glibc /p; /^libgcc-s1 /p' "$out/REVISION")
[[ $(printf '%s\n' "$libs" | wc -l | tr -d ' ') == 2 ]] || {
  echo "REVISION 缺少原生运行库版本" >&2
  exit 1
}
{
  printf 'box64 official %s\n' "$revision"
  printf 'CMake Release; ARM64=ON; BOX32=OFF; NO_LIB_INSTALL=ON\n'
  printf 'interpreter=/sys/kernel/x64loader/lib/ld-linux-aarch64.so.1; DT_RPATH=/sys/kernel/x64loader/lib\n'
  printf 'builder=%s\n' "$image"
  cat "$build_dir/toolchain"
  printf '%s\n' "$libs"
} > "$out/REVISION"
(cd "$out" && shasum -a 256 box64 lib/* licenses/* > SHA256SUMS)

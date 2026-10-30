#!/usr/bin/env bash
# 更新 assets 成品资源：A64 glibc 使用钉死的 Debian 包，x64rt 由 Box64 源码与 shim gate 构建。
# 构建前维护工具；不是产品运行时解包入口。
# 用法: bash fetch_assets.sh [输出目录,默认 core/assets/files/x64rt]
set -euo pipefail

if [[ $# -ge 1 ]]; then
  out=$(cd "$1" && pwd)
else
  out=$(cd "$(dirname "$0")/../../../../assets/files/x64rt" && pwd)
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

BOX64_DEB=box64_0.4.3-3+dfsg-1_arm64.deb
BOX64_URL="https://deb.debian.org/debian/pool/main/b/box64/$BOX64_DEB"
BOX64_SHA=136cf47a54345d180cdcdb61ac320717d50047d6c0d13ca5e3f6335cd7e1bdbf
GLIBC_DEB=libc6_2.44-2_arm64.deb
GLIBC_URL="https://snapshot.debian.org/archive/debian/20260929T000000Z/pool/main/g/glibc/$GLIBC_DEB"
GLIBC_SHA=e00a9157ce5b3dce34f1b907d013245b55849c3d0918db7ec6002d4f06fb4bba
GCC_DEB=libgcc-s1_16.2.0-3_arm64.deb
GCC_URL="https://snapshot.debian.org/archive/debian/20260929T000000Z/pool/main/g/gcc-16/$GCC_DEB"
GCC_SHA=0b64848c56954c919709a045dc77972d5787922e3585795bfe2fcb1009647bad
GCC_BASE_DEB=gcc-16-base_16.2.0-3_arm64.deb
GCC_BASE_URL="https://snapshot.debian.org/archive/debian/20260929T000000Z/pool/main/g/gcc-16/$GCC_BASE_DEB"
GCC_BASE_SHA=c9c21cce3ac88d1e8bcf1b990c9589cb6ed7cf4cfb84d6eb7efd35a79896251a

fetch() {
  local url=$1 sha=$2 file=$3
  curl -fSL --retry 3 -o "$file" "$url"
  echo "$sha  $file" | shasum -a 256 -c - >/dev/null
}

extract_deb() {
  local deb=$1 dir=$2
  mkdir -p "$dir"
  (cd "$dir" && ar x "$deb" data.tar.xz && tar xf data.tar.xz && rm data.tar.xz)
}

fetch "$BOX64_URL" "$BOX64_SHA" "$work/$BOX64_DEB"
fetch "$GLIBC_URL" "$GLIBC_SHA" "$work/$GLIBC_DEB"
fetch "$GCC_URL" "$GCC_SHA" "$work/$GCC_DEB"
fetch "$GCC_BASE_URL" "$GCC_BASE_SHA" "$work/$GCC_BASE_DEB"
extract_deb "$work/$BOX64_DEB" "$work/box64"
extract_deb "$work/$GLIBC_DEB" "$work/glibc"
extract_deb "$work/$GCC_DEB" "$work/libgcc"
extract_deb "$work/$GCC_BASE_DEB" "$work/gcc-base"

mkdir -p "$out/lib" "$out/licenses"
repo=$(cd "$(dirname "$0")/../../../../.." && pwd)
python3 "$repo/shim/x64rt/tools/build.py" "$work/x64rt-build"
cp "$work/x64rt-build/build/rosetta" "$out/rosetta"
# 资源只保留运行时内容；dynsym 必须保留给 Box64 的 wrapped 符号解析。
sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
ndk_version=$(sed -n 's/^ndkVersion=//p' "$repo/gradle.properties")
prebuilt=$(find "$sdk/ndk/$ndk_version/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)
"$prebuilt/bin/llvm-objcopy" --strip-all "$out/rosetta" "$work/rosetta.stripped"
mv "$work/rosetta.stripped" "$out/rosetta"
cp "$work/box64/etc/box64.box64rc" "$out/lib/box64rc"
cp "$work/box64/usr/share/doc/box64/copyright" "$out/licenses/box64"
for f in ld-linux-aarch64.so.1 libc.so.6 libdl.so.2 libm.so.6 libmvec.so.1 \
         libnss_dns.so.2 libnss_files.so.2 libpthread.so.0 libresolv.so.2 \
         librt.so.1 libutil.so.1; do
  cp "$work/glibc/usr/lib/aarch64-linux-gnu/$f" "$out/lib/$f"
done
cp "$work/libgcc/usr/lib/aarch64-linux-gnu/libgcc_s.so.1" "$out/lib/libgcc_s.so.1"
cp "$work/glibc/usr/share/doc/libc6/copyright" "$out/licenses/libc6"
cp "$work/gcc-base/usr/share/doc/gcc-16-base/copyright" "$out/licenses/libgcc"

cat > "$out/REVISION" <<'EOF'
x64rt=Box64 mainobj + shim HLT gate (source-built; no Box64 interpreter or dynarec)
box64-source=e2345d735af36f7915ab861a55b489d69f2350c7; 官方源码 e2345d735af36f7915ab861a55b489d69f2350c7
interpreter=/sys/kernel/x64rt/lib/ld-linux-aarch64.so.1; DT_RPATH=/sys/kernel/x64rt/lib
A64 wrapped libraries execute through shim's A64 frontend; no x64 ld-linux or x64 glibc.
glibc 2.44-2 (Debian arm64 libc6 闭包; ELF 自包含装载,不注入 LD_LIBRARY_PATH)
libgcc-s1 16.2.0-3 (Debian arm64; glibc pthread 退出/取消的延迟依赖)
EOF
(cd "$out" && shasum -a 256 rosetta lib/* licenses/* > SHA256SUMS)
echo "载荷已重建: $out"

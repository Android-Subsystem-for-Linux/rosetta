#!/usr/bin/env bash
# 更新 assets 成品资源：不编译 Box64，下载 URL 与 sha256 钉死。
# 构建前维护工具；不是产品运行时解包入口。
# 用法: bash fetch_assets.sh [输出目录,默认 core/assets/files/x64loader]
set -euo pipefail

if [[ $# -ge 1 ]]; then
  out=$(cd "$1" && pwd)
else
  out=$(cd "$(dirname "$0")/../../../../assets/files/x64loader" && pwd)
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
cp "$work/box64/usr/bin/box64" "$out/box64"
# 每次从原始成品开始，只适配资源树中的 ELF 装载元数据。
# 先设置 RPATH 再扩展 interpreter，避免同时扩展导致 LOAD 段重叠。
patchelf --page-size 65536 --force-rpath --set-rpath /sys/kernel/x64loader/lib "$out/box64"
patchelf --page-size 65536 \
  --set-interpreter /sys/kernel/x64loader/lib/ld-linux-aarch64.so.1 "$out/box64"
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
box64 0.4.3-3+dfsg-1 (Debian arm64 预编译成品; 官方源码 e2345d735af36f7915ab861a55b489d69f2350c7)
package=https://deb.debian.org/debian/pool/main/b/box64/box64_0.4.3-3+dfsg-1_arm64.deb
package-sha256=136cf47a54345d180cdcdb61ac320717d50047d6c0d13ca5e3f6335cd7e1bdbf
interpreter=/sys/kernel/x64loader/lib/ld-linux-aarch64.so.1; DT_RPATH=/sys/kernel/x64loader/lib
仅调整 ELF 装载元数据，不维护 Box64 源码或构建。
glibc 2.44-2 (Debian arm64 libc6 闭包; ELF 自包含装载,不注入 LD_LIBRARY_PATH)
libgcc-s1 16.2.0-3 (Debian arm64; glibc pthread 退出/取消的延迟依赖)
EOF
(cd "$out" && shasum -a 256 box64 lib/* licenses/* > SHA256SUMS)
echo "载荷已重建: $out"

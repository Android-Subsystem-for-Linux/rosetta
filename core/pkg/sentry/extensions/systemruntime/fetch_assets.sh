#!/usr/bin/env bash
# 重建 standalone assets：官方 Box64 源码构建，原生库的 URL 与 sha256 钉死。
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

fetch "$GLIBC_URL" "$GLIBC_SHA" "$work/$GLIBC_DEB"
fetch "$GCC_URL" "$GCC_SHA" "$work/$GCC_DEB"
fetch "$GCC_BASE_URL" "$GCC_BASE_SHA" "$work/$GCC_BASE_DEB"
extract_deb "$work/$GLIBC_DEB" "$work/glibc"
extract_deb "$work/$GCC_DEB" "$work/libgcc"
extract_deb "$work/$GCC_BASE_DEB" "$work/gcc-base"

mkdir -p "$out/lib" "$out/licenses"
for f in ld-linux-aarch64.so.1 libc.so.6 libdl.so.2 libm.so.6 libmvec.so.1 \
         libnss_dns.so.2 libnss_files.so.2 libpthread.so.0 libresolv.so.2 \
         librt.so.1 libutil.so.1; do
  cp "$work/glibc/usr/lib/aarch64-linux-gnu/$f" "$out/lib/$f"
done
cp "$work/libgcc/usr/lib/aarch64-linux-gnu/libgcc_s.so.1" "$out/lib/libgcc_s.so.1"
cp "$work/glibc/usr/share/doc/libc6/copyright" "$out/licenses/libc6"
cp "$work/gcc-base/usr/share/doc/gcc-16-base/copyright" "$out/licenses/libgcc"

cat > "$out/REVISION" <<'EOF'
glibc 2.44-2 (Debian arm64 libc6 闭包; ELF 自包含装载,不注入 LD_LIBRARY_PATH)
libgcc-s1 16.2.0-3 (Debian arm64; glibc pthread 退出/取消的延迟依赖)
EOF
script_dir=$(cd "$(dirname "$0")" && pwd)
repo=$(git -C "$script_dir" rev-parse --show-toplevel)
bash "$script_dir/build_box64.sh" "$repo/third_party/box64" "$repo/core/build/box64" "$out"
echo "载荷已重建: $out"

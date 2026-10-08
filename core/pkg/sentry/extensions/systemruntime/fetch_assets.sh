#!/usr/bin/env bash
# 重建 assets/ 载荷:固定版本官方成品,URL 与 sha256 全部钉死。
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
BOX64_URL="http://deb.debian.org/debian/pool/main/b/box64/$BOX64_DEB"
BOX64_SHA=136cf47a54345d180cdcdb61ac320717d50047d6c0d13ca5e3f6335cd7e1bdbf
GLIBC_DEB=libc6_2.44-2_arm64.deb
GLIBC_URL="http://deb.debian.org/debian/pool/main/g/glibc/$GLIBC_DEB"
GLIBC_SHA=e00a9157ce5b3dce34f1b907d013245b55849c3d0918db7ec6002d4f06fb4bba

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
extract_deb "$work/$BOX64_DEB" "$work/box64"
extract_deb "$work/$GLIBC_DEB" "$work/glibc"

mkdir -p "$out/lib" "$out/licenses"
cp "$work/box64/usr/bin/box64" "$out/box64"
# Always patch the original package binary, never an already patched asset.
# glibc uses its real name in the mirrored guest resource tree.
patchelf --set-interpreter /sys/kernel/x64loader/lib/ld-linux-aarch64.so.1 "$out/box64"

for f in ld-linux-aarch64.so.1 libc.so.6 libdl.so.2 libm.so.6 libmvec.so.1 \
         libnss_dns.so.2 libnss_files.so.2 libpthread.so.0 libresolv.so.2 \
         librt.so.1 libutil.so.1; do
  cp "$work/glibc/usr/lib/aarch64-linux-gnu/$f" "$out/lib/$f"
done
cp "$work/box64/etc/box64.box64rc" "$out/lib/box64rc"
cp "$work/box64/usr/share/doc/box64/copyright" "$out/licenses/box64"
cp "$work/glibc/usr/share/doc/libc6/copyright" "$out/licenses/libc6"

(cd "$out" && shasum -a 256 box64 lib/* licenses/* > SHA256SUMS)
cat > "$out/REVISION" <<'EOF'
box64 0.4.3-3+dfsg-1 (Debian arm64 成品; interpreter 改为 /sys/kernel/x64loader/lib/ld-linux-aarch64.so.1)
glibc 2.44-2 (Debian arm64 libc6 闭包; 经 binfmt 注入 LD_LIBRARY_PATH)
抓取于 2026-09-29,复现脚本见 fetch_assets.sh
EOF
echo "载荷已重建: $out"

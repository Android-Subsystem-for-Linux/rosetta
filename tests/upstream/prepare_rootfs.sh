#!/usr/bin/env bash
# 为上游 syscall 套件装配最小的普通 Linux 根文件系统。
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
device=${RUNSC_DEVICE:-emulator-5554}
arch=${TEST_ARCH:-arm64}
case "$arch" in arm64|x86_64) ;; *) echo "未知架构: $arch" >&2; exit 2 ;; esac
package=com.github.rosetta.app
staging="/data/local/tmp/rosetta-upstream/$arch/rootfs"
private="files/upstream-rootfs-$arch"
assets="$repo/tests/build/upstream/$arch/rootfs-assets"
mkdir -p "$assets"

cat > "$assets/passwd" <<'EOF'
root:x:0:0:root:/root:/bin/sh
nobody:x:65534:65534:nobody:/nonexistent:/bin/false
EOF
cat > "$assets/group" <<'EOF'
root:x:0:
nogroup:x:65534:
EOF
cat > "$assets/hosts" <<'EOF'
127.0.0.1 localhost
::1 localhost
EOF
cat > "$assets/nsswitch.conf" <<'EOF'
passwd: files
group: files
hosts: files dns
EOF

adb -s "$device" shell "mkdir -p $staging/bin $staging/etc"
adb -s "$device" shell run-as "$package" mkdir -p \
    "$private/bin" "$private/etc" "$private/sbin" "$private/usr/bin" \
    "$private/usr/lib" "$private/home" "$private/root" "$private/var"

busybox="$repo/app/src/main/assets/rootfs/busybox-aarch64"
adb -s "$device" push "$busybox" "$staging/bin/busybox" >/dev/null 2>&1
adb -s "$device" shell run-as "$package" cp "$staging/bin/busybox" "$private/bin/busybox"
adb -s "$device" shell run-as "$package" chmod 755 "$private/bin/busybox"
for applet in true false sleep sh cat uname ls stat touch mkdir rm cp mv readlink id; do
    adb -s "$device" shell run-as "$package" ln -sf busybox "$private/bin/$applet"
done
# execveat(AT_SYMLINK_NOFOLLOW) 测试要求 /bin/echo 本身是普通文件。
adb -s "$device" shell run-as "$package" rm -f "$private/bin/echo"
adb -s "$device" shell run-as "$package" cp "$private/bin/busybox" "$private/bin/echo"
adb -s "$device" shell run-as "$package" chmod 755 "$private/bin/echo"
adb -s "$device" shell run-as "$package" ln -sf ../../bin/busybox "$private/usr/bin/env"

for name in passwd group hosts nsswitch.conf; do
    adb -s "$device" push "$assets/$name" "$staging/etc/$name" >/dev/null 2>&1
    adb -s "$device" shell run-as "$package" cp "$staging/etc/$name" "$private/etc/$name"
done

aux="$repo/tests/build/upstream/$arch/aux"
if [[ -d "$aux" ]]; then
    remote_aux=_main/test/syscalls/linux
    adb -s "$device" shell "mkdir -p $staging/$remote_aux"
    adb -s "$device" shell run-as "$package" mkdir -p "$private/$remote_aux"
    for file in "$aux"/*; do
        [[ -f "$file" ]] || continue
        name=$(basename "$file")
        if [[ "$name" == bash || "$name" == sleep ]]; then
            adb -s "$device" push "$file" "$staging/bin/$name" >/dev/null 2>&1
            adb -s "$device" shell run-as "$package" rm -f "$private/bin/$name"
            adb -s "$device" shell run-as "$package" cp "$staging/bin/$name" "$private/bin/$name"
            adb -s "$device" shell run-as "$package" chmod 755 "$private/bin/$name"
            continue
        fi
        if [[ "$name" == test_app ]]; then
            test_app_path=_main/test/cmd/test_app
            adb -s "$device" shell "mkdir -p $staging/$test_app_path"
            adb -s "$device" shell run-as "$package" mkdir -p "$private/$test_app_path"
            adb -s "$device" push "$file" "$staging/$test_app_path/test_app" >/dev/null 2>&1
            adb -s "$device" shell run-as "$package" cp \
                "$staging/$test_app_path/test_app" "$private/$test_app_path/test_app"
            adb -s "$device" shell run-as "$package" chmod 755 "$private/$test_app_path/test_app"
            continue
        fi
        adb -s "$device" push "$file" "$staging/$remote_aux/$name" >/dev/null 2>&1
        adb -s "$device" shell run-as "$package" cp \
            "$staging/$remote_aux/$name" "$private/$remote_aux/$name"
        adb -s "$device" shell run-as "$package" chmod 755 "$private/$remote_aux/$name"
    done
fi

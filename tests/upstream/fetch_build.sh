#!/usr/bin/env bash
# 固定 gVisor release，分别原生构建 arm64/x86_64 syscall baseline。Bazel 只服务测试件。
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
source_repo="$repo/third_party/gvisor"
# 测试件与 third_party/gvisor 的上游基线同一 release；go 分支合并点见 docs/development/upstream-tests.md。
tag=release-20261109.0
commit=a0e6be6fb5e03d8ebea13592f36a097c7e9a41b9
arch=${1:-arm64}
case "$arch" in
    arm64) docker_platform=linux/arm64; triplet=aarch64-linux-gnu; bazel_arch=arm64; bazel_config= ;;
    x86_64) docker_platform=linux/arm64; triplet=x86_64-linux-gnu; bazel_arch=arm64; bazel_config=--config=x86_64 ;;
    *) echo "用法: $0 [arm64|x86_64]" >&2; exit 2 ;;
esac
out=${TEST_OUT_DIR:-$repo/tests/build/upstream/$arch}
cache="$repo/tests/build/upstream/cache"
mkdir -p "$out/bin" "$out/lib" "$cache"

actual=$(git -C "$source_repo" rev-parse "$tag^{}")
if [[ "$actual" != "$commit" ]]; then
    echo "gVisor release 节点不符: $actual" >&2
    exit 1
fi
version=$(git -C "$source_repo" show "$commit:images/default/bazelversion")
if [[ "$version" != 9.3.1 ]]; then
    echo "Bazel 版本不符: $version" >&2
    exit 1
fi

archive="$cache/gvisor-$commit.tar"
if [[ ! -f "$archive" ]]; then
    git -C "$source_repo" archive "$commit" -o "$archive"
fi

bazel="$cache/bazel-$version-linux-$bazel_arch"
checksum="$bazel.sha256"
base="https://github.com/bazelbuild/bazel/releases/download/$version"
if [[ ! -f "$bazel" ]]; then
    curl -fL --retry 3 -o "$bazel" "$base/$(basename "$bazel")"
fi
if [[ ! -f "$checksum" ]]; then
    curl -fL --retry 3 -o "$checksum" "$base/$(basename "$checksum")"
fi
expected=$(awk 'NR==1 {print $1}' "$checksum")
actual=$(shasum -a 256 "$bazel" | awk '{print $1}')
if [[ "$actual" != "$expected" ]]; then
    echo "Bazel 校验失败" >&2
    exit 1
fi
chmod 755 "$bazel"

# Go 模块经宿主配置的代理下载;完整性仍由 gVisor 仓库的 go.sum 固定。
goproxy=${TEST_GOPROXY:-$(go env GOPROXY 2>/dev/null || echo https://proxy.golang.org)}

image="rosetta-upstream-baseline:$bazel_arch"
if ! docker image inspect "$image" >/dev/null 2>&1; then
    docker build --platform "$docker_platform" -t "$image" -f "$repo/tests/upstream/Dockerfile" "$repo/tests/upstream"
fi

docker run --rm --platform "$docker_platform" \
    -v "$archive:/source.tar:ro" \
    -v "$bazel:/usr/local/bin/bazel:ro" \
    -v "$cache:/cache" \
    -v "$out:/out" \
    -e "TEST_TRIPLET=$triplet" \
    -e LANG=C.UTF-8 -e LC_ALL=C.UTF-8 -e "TEST_GOPROXY=$goproxy" \
    -e "TEST_BAZEL_CONFIG=$bazel_config" \
    "$image" bash -euo pipefail -c '
        mkdir /source
        tar -xf /source.tar -C /source
        cd /source
        # Go SDK 含非 ASCII 文件名;JVM 必须按 UTF-8 处理路径,并关闭会搬移
        # 外部仓库目录的 repo contents cache。
        bazel --output_user_root=/tmp/bazel-root \
            --host_jvm_args=-Dsun.jnu.encoding=UTF-8 --host_jvm_args=-Dfile.encoding=UTF-8 build \
            $TEST_BAZEL_CONFIG --jobs=4 --noshow_progress --repository_cache=/cache/repositories \
            --repo_contents_cache= \
            --repo_env=GOPROXY="$TEST_GOPROXY" \
            //test/syscalls/linux/... //test/cmd/test_app:test_app
        find -L bazel-bin/test/syscalls/linux -maxdepth 1 -type f \
            -name "*_test" -executable -exec cp -L {} /out/bin/ \;
        bazel --output_user_root=/tmp/bazel-root \
            --host_jvm_args=-Dsun.jnu.encoding=UTF-8 --host_jvm_args=-Dfile.encoding=UTF-8 query \
            "kind(cc_binary, //test/syscalls/linux/...)" \
            | sed "s|//test/syscalls/linux:||" | sort > /out/targets.txt
        bazel --output_user_root=/tmp/bazel-root \
            --host_jvm_args=-Dsun.jnu.encoding=UTF-8 --host_jvm_args=-Dfile.encoding=UTF-8 query \
            --output=xml --xml:default_values \
            '"'"'filter("_runsc_systrap(_overlay)?(_directfs)?(_nftables)?$", //test/syscalls:all)'"'"' \
            > /out/upstream-rules.xml
        mkdir -p /out/aux
        while IFS= read -r name; do
            case "$name" in
                *_test) ;;
                *) cp -L "bazel-bin/test/syscalls/linux/$name" "/out/aux/$name" ;;
            esac
        done < /out/targets.txt
        cp -L bazel-bin/test/syscalls/linux/exit_script /out/aux/exit_script
        cp -L bazel-bin/test/cmd/test_app/test_app_/test_app /out/aux/test_app
        triplet="$TEST_TRIPLET"
        if [[ "$triplet" == aarch64-linux-gnu ]]; then
            cp -L /bin/bash /out/aux/bash
            cp -L /bin/sleep /out/aux/sleep
        fi
        mkdir -p /out/lib/$triplet
        if [[ "$triplet" == aarch64-linux-gnu ]]; then
            cp -L /lib/ld-linux-aarch64.so.1 /out/lib/
            for lib in libc.so.6 libm.so.6 libstdc++.so.6 libgcc_s.so.1 libtinfo.so.6 \
                       libnss_files.so.2 libnss_dns.so.2 libresolv.so.2; do
                cp -L "/lib/$triplet/$lib" "/out/lib/$triplet/"
            done
        fi
        echo "$triplet 测试件: $(find /out/bin -maxdepth 1 -name "*_test" | wc -l)"
    '

python3 "$repo/tests/upstream/policy.py" --verify-bazel "$out/upstream-rules.xml" \
    --verify-binaries "$out/targets.txt" --output "$out/policy.json"

if [[ "$arch" == x86_64 ]]; then
    runtime_image=rosetta-upstream-baseline:x86_64
    if ! docker image inspect "$runtime_image" >/dev/null 2>&1; then
        docker build --platform linux/amd64 -t "$runtime_image" \
            -f "$repo/tests/upstream/Dockerfile" "$repo/tests/upstream"
    fi
    docker run --rm --platform linux/amd64 \
        -v "$out:/out" "$runtime_image" bash -euo pipefail -c '
            triplet=x86_64-linux-gnu
            mkdir -p /out/lib64 /out/lib/$triplet
            cp -L /lib64/ld-linux-x86-64.so.2 /out/lib64/
            cp -L /bin/bash /out/aux/bash
            for lib in libc.so.6 libm.so.6 libstdc++.so.6 libgcc_s.so.1 libtinfo.so.6 \
                       libnss_files.so.2 libnss_dns.so.2 libresolv.so.2; do
                cp -L "/lib/$triplet/$lib" "/out/lib/$triplet/"
            done
        '
fi

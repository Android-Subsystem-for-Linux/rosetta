#!/usr/bin/env python3
"""构建 xta64：Box64 兼容层加 /dev/shim 执行入口，输出 aarch64 Linux glibc 的 loader。

Box64 的 CMakeLists 会把生成文件写回源码目录，因此先把未修改的子模块复制到构建目录，
再以 CMAKE_PROJECT_INCLUDE 注入 shim/xta64/cmake/xta64.cmake；子模块本身保持只读。
"""
import argparse
import os
from pathlib import Path
import shutil
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="构建目录，例如 tests/build/xta64/box64")
    parser.add_argument("--library-dir", default="/sys/kernel/xta64/lib",
                        help="guest 内 A64 glibc 与 ld-linux 的目录")
    parser.add_argument("--target", choices=["loader", "xta64_floating_test"], default="loader",
                        help="构建 loader 或其独立 FPU 状态适配探针")
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[3]
    box64 = repo / "third_party/box64"
    output = args.output.resolve()
    source = output / "source"
    build = output / "build"
    output.mkdir(parents=True, exist_ok=True)

    # 测试件不参与构建；CMake 配置只引用 tests/box64-bash。
    subprocess.run(["rsync", "-a", "--delete", "--exclude=/.git", "--exclude=/tests/",
                    f"{box64}/", f"{source}/"], check=True)
    (source / "tests").mkdir(exist_ok=True)
    shutil.copy2(box64 / "tests/box64-bash", source / "tests/box64-bash")

    environment = os.environ.copy()
    environment["SOURCE_DATE_EPOCH"] = subprocess.check_output(
        ["git", "-C", str(box64), "log", "-1", "--format=%ct"], text=True).strip()
    xta64 = repo / "shim/xta64"
    subprocess.run([
        "cmake", "-S", str(source), "-B", str(build), "-G", "Ninja",
        f"-DCMAKE_TOOLCHAIN_FILE={xta64 / 'cmake/aarch64-linux-gnu.cmake'}",
        f"-DCMAKE_PROJECT_INCLUDE={xta64 / 'cmake/xta64.cmake'}",
        f"-DXTA64_SHIM_DIR={repo / 'shim'}",
        f"-DXTA64_CARGO_TARGET_DIR={repo / 'shim/target'}",
        f"-DXTA64_LIBRARY_DIR={args.library_dir}",
        "-DCMAKE_BUILD_TYPE=RelWithDebInfo",
        "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON",
        "-DARM64=ON", "-DARM_DYNAREC=OFF", "-DBOX32=OFF",
        "-DNOGIT=ON", "-DNO_LIB_INSTALL=ON", "-DNO_CONF_INSTALL=ON",
    ], check=True, env=environment)
    subprocess.run(["ninja", "-C", str(build), args.target], check=True, env=environment)
    print(build / args.target)


if __name__ == "__main__":
    main()

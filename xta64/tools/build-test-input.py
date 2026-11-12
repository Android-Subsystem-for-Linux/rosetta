#!/usr/bin/env python3
"""构建 Box64 兼容层与原始 x64 Hosted 验证输入；产物归 tests/build，不进入资源或产品。"""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    parser.add_argument("--zig", default="zig")
    parser.add_argument("--manifest", type=Path,
                        help="原始 Box64 CTest manifest；同时复制全部测试件与 Box64 自带的未 wrapped x64 库")
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[2]
    output = args.output.resolve()
    rootfs = output / "rootfs"
    if rootfs.exists():
        shutil.rmtree(rootfs)
    rootfs.mkdir(parents=True)
    commands = []

    def run(command, **kwargs):
        commands.append(command)
        subprocess.run(command, check=True, **kwargs)

    run(["cargo", "run", "--quiet", "--locked", "--manifest-path",
         str(repo / "xta64/tools/xta64-build/Cargo.toml"), "--", "loader", str(output / "box64")], cwd=repo)
    shutil.copy2(output / "box64/loader", rootfs / "loader")

    # A64 glibc 与 ld-linux 随测试提供；不复制 x64 glibc 或 x64 ld-linux。
    libraries = rootfs / "sys/kernel/xta64/lib"
    libraries.mkdir(parents=True)
    for path in (repo / "core/assets/files/xta64/lib").iterdir():
        if path.is_file():
            shutil.copy2(path, libraries / path.name)
    shutil.copy2(repo / "third_party/box64/tests/test01", rootfs / "dynamic")

    if args.manifest:
        manifest = json.loads(args.manifest.read_text())
        for test in manifest["tests"]:
            definitions = dict(
                item.split("=", 1) for item in test["command"]
                if item.startswith("TEST_") and "=" in item
            )
            source = Path(definitions["TEST_ARGS"])
            destination = rootfs / "box64" / source.relative_to(repo / "third_party/box64")
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
        # 这些是 Box64 明确保留为模拟执行的库，不是 x64 glibc 主路径。
        for source in (repo / "third_party/box64/x64lib").iterdir():
            if source.is_file():
                destination = rootfs / "box64/x64lib" / source.name
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source, destination)

    for name, source in [
        ("guest", "write_exit.s"),
        ("bss", "bss_exit.s"),
        ("brk", "brk_exit.s"),
        ("clone-stack", "clone_stack.s"),
        ("signal-ymm", "signal_ymm.s"),
        ("smc", "smc.s"),
    ]:
        run(
            [
                args.zig,
                "cc",
                "-target",
                "x86_64-linux-musl",
                "-static",
                "-nostdlib",
                "-no-pie",
                "-Wl,-e,_start",
                "-Wl,--build-id=none",
                str(repo / "xta64/tests/guest" / source),
                "-o",
                str(rootfs / name),
            ],
            cwd=repo,
        )

    def sha256(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    patch = subprocess.check_output(["git", "diff", "--", "shim", "xta64", "Cargo.toml", "Cargo.lock",\n                ".cargo", "rust-toolchain.toml"], cwd=repo)
    identity = {
        "source_commit": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip(),
        "source_patch_sha256": hashlib.sha256(patch).hexdigest(),
        "commands": commands,
        "zig": subprocess.check_output([args.zig, "version"], text=True).strip(),
        "files": {
            path.relative_to(rootfs).as_posix(): {"sha256": sha256(path), "bytes": path.stat().st_size}
            for path in sorted(rootfs.rglob("*"))
            if path.is_file()
        },
    }
    (output / "identity.json").write_text(json.dumps(identity, indent=2) + "\n")
    print(rootfs)


if __name__ == "__main__":
    main()

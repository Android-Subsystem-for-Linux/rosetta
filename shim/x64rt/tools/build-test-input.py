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
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[3]
    output = args.output.resolve()
    rootfs = output / "rootfs"
    if rootfs.exists():
        shutil.rmtree(rootfs)
    rootfs.mkdir(parents=True)
    commands = []

    def run(command, **kwargs):
        commands.append(command)
        subprocess.run(command, check=True, **kwargs)

    run(["python3", str(repo / "shim/x64rt/tools/build.py"), str(output / "box64")], cwd=repo)
    shutil.copy2(output / "box64/build/rosetta", rootfs / "rosetta")

    # A64 glibc 与 ld-linux 是唯一随测试提供的运行库；不复制任何 x64 运行库。
    libraries = rootfs / "sys/kernel/x64rt/lib"
    libraries.mkdir(parents=True)
    for path in (repo / "core/assets/files/x64rt/lib").iterdir():
        if path.is_file():
            shutil.copy2(path, libraries / path.name)
    shutil.copy2(repo / "third_party/box64/tests/test01", rootfs / "dynamic")

    for name, source in [
        ("guest", "write_exit.s"),
        ("bss", "bss_exit.s"),
        ("brk", "brk_exit.s"),
        ("clone-stack", "clone_stack.s"),
        ("signal-ymm", "signal_ymm.s"),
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
                str(repo / "shim/x64rt/tests/guest" / source),
                "-o",
                str(rootfs / name),
            ],
            cwd=repo,
        )

    def sha256(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    patch = subprocess.check_output(["git", "diff", "--", "shim"], cwd=repo)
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

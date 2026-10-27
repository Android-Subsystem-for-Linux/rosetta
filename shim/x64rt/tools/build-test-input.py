#!/usr/bin/env python3
"""构建 x64rt 静态与动态 Hosted 验证输入；产物归 tests/build，不进入资源或产品。"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    parser.add_argument("--zig", default="zig")
    parser.add_argument(
        "--x64-runtime",
        type=Path,
        default=Path("tests/build/upstream/x86_64"),
        help="原始 x64 ld-linux/libc 运行库目录",
    )
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[3]
    output = args.output.resolve()
    rootfs = output / "rootfs"
    rootfs.mkdir(parents=True, exist_ok=True)
    commands = []

    def run(command, **kwargs):
        commands.append(command)
        subprocess.run(command, check=True, **kwargs)

    host = next(
        line.split(": ", 1)[1]
        for line in subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
        if line.startswith("host: ")
    )
    sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
    linker = sysroot / "lib" / "rustlib" / host / "bin" / "rust-lld"
    if not linker.is_file():
        raise FileNotFoundError(f"Rust LLD not found: {linker}")
    environment = os.environ.copy()
    environment.update(
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=str(linker),
        CC_aarch64_unknown_linux_musl=str(repo / "shim/x64rt/tools/musl-cc.sh"),
        AR_aarch64_unknown_linux_musl=f"{args.zig} ar",
    )
    run(
        [
            "cargo",
            "build",
            "--locked",
            "--manifest-path",
            str(repo / "shim/x64rt/Cargo.toml"),
            "--target",
            "aarch64-unknown-linux-musl",
            "--release",
        ],
        cwd=repo,
        env=environment,
    )
    shutil.copy2(
        repo / "shim/x64rt/target/aarch64-unknown-linux-musl/release/x64rt",
        rootfs / "rosetta",
    )
    for name, source in [("guest", "write_exit.s"), ("bss", "bss_exit.s")]:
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
    shutil.copy2(repo / "third_party/box64/tests/test01", rootfs / "dynamic")
    runtime = (repo / args.x64_runtime).resolve()
    if not runtime.is_dir():
        raise FileNotFoundError(f"x64 runtime input not found: {runtime}")
    shutil.copytree(runtime / "lib64", rootfs / "lib64", dirs_exist_ok=True)
    shutil.copytree(
        runtime / "lib/x86_64-linux-gnu",
        rootfs / "lib/x86_64-linux-gnu",
        dirs_exist_ok=True,
    )

    def sha256(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    patch = subprocess.check_output(["git", "diff", "--", "shim"], cwd=repo)
    identity = {
        "source_commit": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip(),
        "source_patch_sha256": hashlib.sha256(patch).hexdigest(),
        "commands": commands,
        "zig": subprocess.check_output([args.zig, "version"], text=True).strip(),
        "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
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

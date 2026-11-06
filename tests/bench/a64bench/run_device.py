#!/usr/bin/env python3
"""在一台 Android 设备上用同一 a64bench ELF 交替运行原生与容器 DBT 核。

产物写入 --out 目录：每轮的 native-N.jsonl / guest-N.jsonl、identity.json
（APK、ELF、runsc 指纹与设备信息）以及 comparison.txt。轮次交替执行，
降低设备温度与调频在先后两侧之间造成的系统偏差。
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
import subprocess
import sys
import time
import tempfile
from pathlib import Path

PACKAGE = "com.github.rosetta.app"
REPO = Path(__file__).resolve().parents[3]
ELF = REPO / "tests/bench/a64bench/target/aarch64-unknown-linux-musl/release/a64bench"
RUNSC = REPO / "tests/build/runsc"
REMOTE_ELF = "/data/local/tmp/a64bench"
ROOTFS = "files/bench-rootfs"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Device:
    def __init__(self, serial: str):
        self.base = ["adb", "-s", serial]
        self.serial = serial

    def run(self, *args: str, timeout: int = 900) -> subprocess.CompletedProcess:
        return subprocess.run(self.base + list(args), capture_output=True, text=True, timeout=timeout)

    def check(self, *args: str) -> str:
        result = self.run(*args)
        if result.returncode != 0:
            raise RuntimeError(f"adb {' '.join(args)} 失败: {result.stderr.strip()}")
        return result.stdout

    def runsc(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run([str(RUNSC), *args], stdin=subprocess.DEVNULL, env={**os.environ, "ANDROID_SERIAL": self.serial},
                              capture_output=True, text=True, timeout=900)

    def app(self, *args: str) -> str:
        return self.check("shell", "run-as", PACKAGE, *args)


def prepare(device: Device, apk: Path | None, staged: bool = False) -> dict:
    if apk is not None and staged:
        raise RuntimeError("--staged 只用于已布置好的安装，不能同时指定 --apk")
    if apk is not None:
        packages = device.check("shell", "pm", "list", "packages", PACKAGE).splitlines()
        if f"package:{PACKAGE}" in packages:
            # MIUI 限制 shell 清应用数据；debug 包以自身 UID 清除自己的数据。
            device.app("pm", "clear", PACKAGE)
        device.check("install", "-r", str(apk))
        # 与正式安装一致地预先处理 dex,否则每个 Worker 出生都要现场解压校验。
        device.check("shell", "cmd", "package", "compile", "-m", "speed", "-f", PACKAGE)
    # 部分厂商 ROM(如 MIUI)在重新安装后拒绝启动未打开过的应用的服务,
    # 先打开一次主界面,runsc 门铃才能拉起 SupervisorService。
    device.check("shell", "am", "start", "-n", f"{PACKAGE}/{PACKAGE}.MainActivity")
    time.sleep(2)
    installed = device.check("shell", "pm", "path", PACKAGE).strip().splitlines()[0].removeprefix("package:")
    device.check("push", str(ELF), REMOTE_ELF)
    device.check("shell", "chmod", "755", REMOTE_ELF)
    # release 包不可 run-as：容器 rootfs 沿用此前 debug 包用同一 ELF 布置、
    # 由同签名 release 包 install -r 保留下来的数据。
    if not staged:
        device.app("mkdir", "-p", f"{ROOTFS}/bin", f"{ROOTFS}/proc", f"{ROOTFS}/tmp", f"{ROOTFS}/dev")
        device.app("cp", REMOTE_ELF, f"{ROOTFS}/bin/a64bench")
        device.app("chmod", "755", f"{ROOTFS}/bin/a64bench")
    return {
        "device": device.serial,
        "model": device.check("shell", "getprop", "ro.product.model").strip(),
        "soc": device.check("shell", "getprop", "ro.soc.model").strip(),
        "sdk": device.check("shell", "getprop", "ro.build.version.sdk").strip(),
        "apk_sha256": device.check("shell", "sha256sum", installed).split()[0],
        "debuggable": "DEBUGGABLE" in device.check("shell", "dumpsys", "package", PACKAGE),
        "rootfs_staged_earlier": staged,
        "elf_sha256": sha256(ELF),
        "runsc_sha256": sha256(RUNSC),
    }


@contextmanager
def bundle(device: Device, argv: list[str]):
    config = {
        "ociVersion": "1.0.2",
        "process": {"args": ["/bin/a64bench", *argv], "env": ["TEST_TMPDIR=/tmp"], "cwd": "/"},
        "root": {"path": f"/data/user/0/{PACKAGE}/{ROOTFS}"},
        "mounts": [
            {"destination": "/proc", "type": "proc"},
            {"destination": "/tmp", "type": "tmpfs"},
            {"destination": "/dev", "type": "devtmpfs"},
        ],
    }
    ident = f"a64bench-{time.time_ns()}"
    with tempfile.TemporaryDirectory(prefix=ident) as directory:
        (Path(directory) / "config.json").write_text(json.dumps(config))
        yield ident, directory


def measure(device: Device, side: str, argv: list[str]) -> list[str]:
    if side == "native":
        result = device.run("shell", REMOTE_ELF, *argv)
    else:
        with bundle(device, argv) as (ident, local):
            result = device.runsc("-network", "none", "run", "--bundle", local, ident)
    if result.returncode != 0:
        raise RuntimeError(f"{side} 退出 {result.returncode}: {result.stderr[-2000:]}")
    lines = [line for line in result.stdout.splitlines() if line.startswith('{"suite":"dbt"')]
    if len(lines) != 48:
        raise RuntimeError(f"{side} 只输出了 {len(lines)} 条测量记录")
    return lines


def raw(device: Device, argv: list[str]) -> str:
    """在容器内运行任意 a64bench 子命令,原样返回其标准输出。"""
    with bundle(device, argv) as (ident, local):
        result = device.runsc("-network", "none", "run", "--bundle", local, ident)
    if result.returncode != 0:
        raise RuntimeError(f"guest 退出 {result.returncode}: {result.stderr[-2000:]}")
    return result.stdout


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--apk", type=Path, help="先清数据再覆盖安装该 APK；缺省使用设备上已安装的版本")
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--iterations", default="10000000")
    parser.add_argument("--cold-blocks", default="4096")
    parser.add_argument("--raw", help="只在容器内运行给定子命令(如 'forkloop 200')并打印输出")
    parser.add_argument("--staged", action="store_true",
                        help="不经 run-as 布置 rootfs（用于 release 包）：沿用此前 debug 包以同一 ELF 布置的数据")
    args = parser.parse_args()
    if args.raw:
        device = Device(args.device)
        prepare(device, args.apk, args.staged)
        print(raw(device, args.raw.split()), end="")
        return
    if args.out.exists() and any(args.out.iterdir()):
        parser.exit(2, f"{args.out} 非空；每次测量使用新的目录\n")
    args.out.mkdir(parents=True, exist_ok=True)
    device = Device(args.device)
    identity = prepare(device, args.apk, args.staged)
    identity["parameters"] = ["dbt", args.iterations, args.cold_blocks]
    identity["rounds"] = args.rounds
    (args.out / "identity.json").write_text(json.dumps(identity, indent=2) + "\n")
    argv = ["dbt", args.iterations, args.cold_blocks]
    for turn in range(args.rounds):
        for side in ("native", "guest") if turn % 2 == 0 else ("guest", "native"):
            lines = measure(device, side, argv)
            (args.out / f"{side}-{turn}.jsonl").write_text("\n".join(lines) + "\n")
            print(f"round {turn} {side} done", file=sys.stderr, flush=True)
    tables = []
    for turn in range(args.rounds):
        result = subprocess.run(
            [sys.executable, str(REPO / "tests/bench/a64bench/compare_dbt.py"),
             str(args.out / f"native-{turn}.jsonl"), str(args.out / f"guest-{turn}.jsonl")],
            capture_output=True, text=True, check=True)
        tables.append(f"## round {turn}\n\n{result.stdout}")
    (args.out / "comparison.txt").write_text("\n".join(tables))
    print("\n".join(tables))


if __name__ == "__main__":
    main()

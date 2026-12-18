"""Synchronous ADB client for device orchestration tools."""

from __future__ import annotations

import os
import subprocess
import sys
import time
from collections.abc import Sequence
from dataclasses import dataclass
from typing import BinaryIO

from .adb_core import AdbError, build_adb_args, resolve_adb_bin
from .platform import ape_argv
from .subprocess_util import shell_quote, trim_space


@dataclass
class AdbClient:
    """Executes synchronous adb commands against one optional Android device serial."""

    serial: str = ""
    adb_bin: str = ""

    def _bin(self) -> str:
        return self.adb_bin or resolve_adb_bin()

    def argv(self, *args: str) -> list[str]:
        return [self._bin(), *build_adb_args(self.serial, args)]

    def output(self, *args: str, timeout: float | None = None) -> str:
        res = subprocess.run(
            self.argv(*args),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
        if res.returncode != 0:
            err = res.stderr.decode("utf-8", errors="replace").strip()
            raise AdbError(f"adb {' '.join(args)}: exit status {res.returncode}\n{err}")
        return res.stdout.decode("utf-8", errors="replace")

    def combined_output(self, *args: str, timeout: float | None = None) -> bytes:
        res = subprocess.run(
            self.argv(*args),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=timeout,
            check=False,
        )
        if res.returncode != 0:
            detail = trim_space(res.stdout.decode("utf-8", errors="replace"))
            raise AdbError(f"adb {' '.join(args)}: exit status {res.returncode}: {detail}")
        return res.stdout

    def shell(self, *argv: str, timeout: float | None = None) -> str:
        return trim_space(self.output("shell", shell_quote(argv), timeout=timeout))

    def shell_capture(
        self, argv: Sequence[str], *, timeout: float | None = None
    ) -> tuple[int, str, str]:
        res = subprocess.run(
            self.argv("shell", shell_quote(argv)),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
        return (
            res.returncode,
            res.stdout.decode("utf-8", errors="replace"),
            res.stderr.decode("utf-8", errors="replace"),
        )

    def run_as(self, pkg: str, *argv: str, timeout: float | None = None) -> str:
        return self.shell("run-as", pkg, *argv, timeout=timeout)

    def getprop(self, key: str) -> str:
        try:
            return self.shell("getprop", key)
        except AdbError:
            return ""

    def apk_path(self, pkg: str) -> str:
        try:
            out = self.shell("pm", "path", pkg)
        except AdbError as exc:
            raise AdbError(f"{pkg} must be installed as exactly one APK: {exc}") from exc
        paths = out.split()
        if len(paths) != 1 or not paths[0].startswith("package:"):
            raise AdbError(f"{pkg} must be installed as exactly one APK: {out!r}")
        return paths[0].removeprefix("package:")

    def installed_sha256(self, pkg: str) -> str:
        apk = self.apk_path(pkg)
        out = self.shell("sha256sum", apk)
        fields = out.split()
        if not fields:
            raise AdbError(f"sha256sum {apk} returned empty output")
        return fields[0]

    def install_apk(self, apk: str, *, allow_test: bool = False) -> None:
        args = ["install", "-r"]
        if allow_test:
            args.append("-t")
        args.append(apk)
        self.output(*args)

    def start_activity(self, pkg: str, activity: str) -> None:
        self.shell("am", "start", "-W", "-n", f"{pkg}/{activity}")

    def ensure_screen_awake(self) -> None:
        try:
            out = self.shell("dumpsys", "power")
        except AdbError:
            return
        if "mWakefulness=Awake" not in out:
            for cmd in (("input", "keyevent", "KEYCODE_WAKEUP"), ("wm", "dismiss-keyguard")):
                try:
                    self.shell(*cmd)
                except AdbError:
                    pass
            time.sleep(0.4)

    def check_screen_awake(self) -> None:
        try:
            out = self.shell("dumpsys", "power")
        except AdbError:
            out = ""
        if "mWakefulness=Awake" not in out:
            raise AdbError("the device is asleep; big cores are throttled while the screen is off")

    def owner(self, *prefix: str) -> tuple[int, int]:
        vals: list[int] = []
        for flag in ("-u", "-g"):
            out = self.shell(*prefix, "id", flag)
            try:
                vals.append(int(out, 10))
            except ValueError as exc:
                raise AdbError(f"id {flag} on the device: invalid integer {out!r}") from exc
        return vals[0], vals[1]

    def run(
        self,
        argv: Sequence[str],
        *,
        stdout: BinaryIO | None = None,
        stderr: BinaryIO | None = None,
    ) -> int:
        res = subprocess.run(
            self.argv("shell", shell_quote(argv)),
            stdin=subprocess.DEVNULL,
            stdout=stdout,
            stderr=stderr,
            check=False,
        )
        return res.returncode

    def run_logged(self, argv: Sequence[str], log_path: str | os.PathLike[str]) -> int:
        with open(log_path, "wb") as log_file:
            proc = subprocess.Popen(
                self.argv("shell", shell_quote(argv)),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
            )
            assert proc.stdout is not None
            try:
                while True:
                    chunk = proc.stdout.read(8192)
                    if not chunk:
                        break
                    log_file.write(chunk)
                    sys.stdout.buffer.write(chunk)
                    sys.stdout.buffer.flush()
            finally:
                proc.stdout.close()
            return proc.wait()

    def runsc_argv(self, cli: str, *arguments: str) -> list[str]:
        return ape_argv(cli, "--device", self.serial, "runsc", *arguments)

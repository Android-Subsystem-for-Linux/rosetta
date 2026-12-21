"""Synchronous ADB client for device orchestration tools."""

from __future__ import annotations

import hashlib
import os
import subprocess
import time
from collections.abc import Sequence
from dataclasses import dataclass
from typing import BinaryIO

from .adb_core import MAIN_ACTIVITY_COMPONENT, AdbError, build_adb_args, resolve_adb_bin
from .platform import ape_argv
from .subprocess_util import run_process_logged, shell_quote, trim_space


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

    def apk_paths(self, pkg: str) -> list[str]:
        try:
            out = self.shell("pm", "path", pkg)
        except AdbError as exc:
            raise AdbError(f"{pkg} is not installed: {exc}") from exc
        paths: list[str] = []
        for raw_line in out.splitlines():
            line = raw_line.strip()
            if not line:
                continue
            if not line.startswith("package:"):
                raise AdbError(f"unexpected pm path output for {pkg}: {out!r}")
            path = line.removeprefix("package:")
            if not path:
                raise AdbError(f"empty APK path in pm path output for {pkg}: {out!r}")
            paths.append(path)
        if not paths:
            raise AdbError(f"{pkg} is not installed (empty pm path output)")
        return paths

    def apk_path(self, pkg: str) -> str:
        paths = self.apk_paths(pkg)
        for path in paths:
            if path.endswith("/base.apk") or path == "base.apk":
                return path
        return paths[0]

    def installed_sha256(self, pkg: str) -> str:
        paths = sorted(self.apk_paths(pkg))
        out = self.shell("sha256sum", *paths)
        digests: list[tuple[str, str]] = []
        for raw_line in out.splitlines():
            line = raw_line.strip()
            if not line:
                continue
            fields = line.split(None, 1)
            if not fields or not fields[0]:
                continue
            digest = fields[0]
            path = fields[1].strip() if len(fields) > 1 else ""
            digests.append((path, digest))
        if len(digests) != len(paths):
            raise AdbError(
                f"sha256sum returned {len(digests)} line(s) for {len(paths)} APK(s) of {pkg}: {out!r}"
            )
        if len(digests) == 1:
            return digests[0][1]
        digests.sort(key=lambda item: (os.path.basename(item[0]), item[0], item[1]))
        h = hashlib.sha256()
        for path, digest in digests:
            h.update(f"{os.path.basename(path)}={digest}\n".encode())
        return h.hexdigest()

    def install_apk(self, apk: str | os.PathLike[str], *, allow_test: bool = False) -> None:
        args = ["install", "-r"]
        if allow_test:
            args.append("-t")
        args.append(os.fspath(apk))
        self.output(*args)

    def install_multiple(
        self,
        apks: Sequence[str | os.PathLike[str]],
        *,
        allow_test: bool = True,
        replace: bool = True,
    ) -> None:
        if not apks:
            raise ValueError("install_multiple requires at least one APK path")
        args = ["install-multiple"]
        if replace:
            args.append("-r")
        if allow_test:
            args.append("-t")
        args.extend(os.fspath(apk) for apk in apks)
        self.output(*args)

    def start_main_activity(self) -> None:
        self.shell("am", "start", "-W", "-n", MAIN_ACTIVITY_COMPONENT)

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
        return run_process_logged(self.argv("shell", shell_quote(argv)), log_path)

    def devtools_argv(self, cli: str, *arguments: str) -> list[str]:
        prefix = ["--device", self.serial] if self.serial else []
        return ape_argv(cli, *prefix, *arguments)

    def runsc_argv(self, cli: str, *arguments: str) -> list[str]:
        return self.devtools_argv(cli, "runsc", *arguments)

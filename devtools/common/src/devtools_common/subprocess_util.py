"""Sync and async subprocess runners with stdin=DEVNULL, timeout termination, and POSIX quoting."""

from __future__ import annotations

import asyncio
import shlex
import subprocess
from collections.abc import Mapping, Sequence
from dataclasses import dataclass

from .platform import CancelError, CancelToken


def trim_space(value: str) -> str:
    return value.strip(" \t\r\n")


def shell_quote(argv: Sequence[str]) -> str:
    """Join argv into one POSIX shell command string suitable for `adb shell`."""
    return shlex.join(argv)


@dataclass(frozen=True)
class ExecResult:
    exit_code: int
    stdout: bytes
    stderr: bytes
    timed_out: bool
    aborted: bool
    spawn_error: str

    def format_error(self, prefix: str, *, prefer_stderr: bool = False) -> str | None:
        if not (self.spawn_error or self.timed_out or self.aborted or self.exit_code != 0):
            return None
        if self.spawn_error:
            reason = self.spawn_error
        elif self.aborted:
            reason = "context canceled"
        elif self.timed_out:
            reason = "context deadline exceeded"
        else:
            reason = f"exit status {self.exit_code}"
        raw = (self.stderr or self.stdout) if prefer_stderr else self.stdout
        detail = trim_space(raw.decode("utf-8", errors="replace"))
        suffix = f": {detail}" if detail else ""
        return f"{prefix}: {reason}{suffix}"


async def _terminate_and_reap(proc: asyncio.subprocess.Process) -> None:
    if proc.returncode is not None:
        return
    try:
        proc.kill()
    except OSError:
        pass
    try:
        await asyncio.wait_for(proc.wait(), timeout=2.0)
    except TimeoutError:
        pass


async def exec_file(
    file: str,
    args: Sequence[str],
    *,
    timeout_ms: int = 0,
    cancel: CancelToken | None = None,
    merge_stderr: bool = False,
) -> ExecResult:
    """Spawn an external binary with stdin=DEVNULL, bounded timeout, and cancellation support."""
    if cancel is not None and cancel.cancelled:
        return ExecResult(
            exit_code=-1,
            stdout=b"",
            stderr=b"",
            timed_out=False,
            aborted=True,
            spawn_error="",
        )

    try:
        proc = await asyncio.create_subprocess_exec(
            file,
            *args,
            stdin=subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.STDOUT if merge_stderr else asyncio.subprocess.PIPE,
        )
    except OSError as exc:
        return ExecResult(
            exit_code=-1,
            stdout=b"",
            stderr=b"",
            timed_out=False,
            aborted=False,
            spawn_error=str(exc),
        )

    comm_task = asyncio.create_task(proc.communicate())
    timeout_sec = timeout_ms / 1000.0 if timeout_ms > 0 else None

    timed_out = False
    aborted = False
    try:
        try:
            stdout_bytes, stderr_bytes = await CancelToken.race(
                comm_task, cancel, timeout=timeout_sec
            )
            return ExecResult(
                exit_code=int(proc.returncode if proc.returncode is not None else -1),
                stdout=stdout_bytes or b"",
                stderr=b"" if merge_stderr else (stderr_bytes or b""),
                timed_out=False,
                aborted=False,
                spawn_error="",
            )
        except CancelError:
            aborted = True
        except TimeoutError:
            timed_out = True

        await _terminate_and_reap(proc)
        try:
            stdout_bytes, stderr_bytes = await asyncio.wait_for(comm_task, timeout=2.0)
        except (TimeoutError, asyncio.CancelledError, OSError):
            comm_task.cancel()
            stdout_bytes, stderr_bytes = b"", b""
        return ExecResult(
            exit_code=int(proc.returncode if proc.returncode is not None else -1),
            stdout=stdout_bytes or b"",
            stderr=b"" if merge_stderr else (stderr_bytes or b""),
            timed_out=timed_out,
            aborted=aborted,
            spawn_error="",
        )
    except asyncio.CancelledError:
        await _terminate_and_reap(proc)
        comm_task.cancel()
        raise
    finally:
        transport = getattr(proc, "_transport", None)
        if isinstance(transport, asyncio.BaseTransport):
            transport.close()


def run_process(
    argv: Sequence[str],
    *,
    cwd: str | None = None,
    env: Mapping[str, str] | None = None,
    timeout: float | None = None,
    stdin_devnull: bool = True,
    capture_output: bool = False,
    merge_stderr: bool = False,
) -> subprocess.CompletedProcess[bytes]:
    """Run one synchronous host subprocess returning raw bytes when captured."""
    stdin_arg = subprocess.DEVNULL if stdin_devnull else None
    stdout_arg = subprocess.PIPE if capture_output else None
    if capture_output:
        stderr_arg = subprocess.STDOUT if merge_stderr else subprocess.PIPE
    else:
        stderr_arg = None
    return subprocess.run(
        list(argv),
        cwd=cwd,
        env=dict(env) if env is not None else None,
        stdin=stdin_arg,
        stdout=stdout_arg,
        stderr=stderr_arg,
        timeout=timeout,
        check=False,
    )

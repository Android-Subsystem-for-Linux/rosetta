"""Async subprocess runner enforcing stdin=DEVNULL, timeout termination, and cancellation."""

from __future__ import annotations

import asyncio
import subprocess
from collections.abc import Sequence
from dataclasses import dataclass

from .io_util import trim_space
from .platform_util import CancelToken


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
    cancel_task: asyncio.Task[None] | None = (
        asyncio.create_task(cancel.wait()) if cancel is not None else None
    )
    timeout_sec = timeout_ms / 1000.0 if timeout_ms > 0 else None

    wait_set: set[asyncio.Task[object]] = {comm_task}
    if cancel_task is not None:
        wait_set.add(cancel_task)

    timed_out = False
    aborted = False
    try:
        done, _ = await asyncio.wait(
            wait_set,
            timeout=timeout_sec,
            return_when=asyncio.FIRST_COMPLETED,
        )
        if comm_task in done:
            stdout_bytes, stderr_bytes = comm_task.result()
            return ExecResult(
                exit_code=int(proc.returncode if proc.returncode is not None else -1),
                stdout=stdout_bytes or b"",
                stderr=b"" if merge_stderr else (stderr_bytes or b""),
                timed_out=False,
                aborted=False,
                spawn_error="",
            )

        if cancel_task is not None and cancel_task in done:
            aborted = True
        else:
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
        if cancel_task is not None and not cancel_task.done():
            cancel_task.cancel()
        transport = getattr(proc, "_transport", None)
        if isinstance(transport, asyncio.BaseTransport):
            transport.close()

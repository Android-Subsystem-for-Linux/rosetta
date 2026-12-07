"""Subprocess execution with stdin=DEVNULL, timeout kill+reap, and cancellation."""

from __future__ import annotations

import subprocess
import threading
from collections.abc import Mapping, Sequence
from dataclasses import dataclass

from .platform_util import CancelToken


@dataclass(frozen=True)
class ExecFileResult:
    stdout: bytes
    stderr: bytes
    exit_code: int
    timed_out: bool
    aborted: bool
    spawn_error: str


def exec_file(
    executable: str,
    args: Sequence[str],
    *,
    timeout_ms: int = 0,
    cancel: CancelToken | None = None,
    merge_stderr: bool = False,
    cwd: str | None = None,
    env: Mapping[str, str] | None = None,
) -> ExecFileResult:
    """Run an external binary without inheriting parent stdin."""
    if cancel is not None and cancel.cancelled:
        return ExecFileResult(
            stdout=b"",
            stderr=b"",
            exit_code=1,
            timed_out=False,
            aborted=True,
            spawn_error="",
        )

    try:
        proc = subprocess.Popen(
            [executable, *args],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT if merge_stderr else subprocess.PIPE,
            cwd=cwd,
            env=dict(env) if env is not None else None,
        )
    except OSError as exc:
        return ExecFileResult(
            stdout=b"",
            stderr=b"",
            exit_code=127,
            timed_out=False,
            aborted=False,
            spawn_error=str(exc),
        )

    aborted = False
    timed_out = False
    kill_lock = threading.Lock()

    def _kill_proc() -> None:
        with kill_lock:
            if proc.poll() is None:
                try:
                    proc.kill()
                except OSError:
                    pass

    def _on_cancel() -> None:
        nonlocal aborted
        aborted = True
        _kill_proc()

    unreg = cancel.add_callback(_on_cancel) if cancel is not None else (lambda: None)
    timeout_sec = timeout_ms / 1000.0 if timeout_ms > 0 else None
    try:
        try:
            out_bytes, err_bytes = proc.communicate(timeout=timeout_sec)
        except subprocess.TimeoutExpired:
            timed_out = True
            _kill_proc()
            out_bytes, err_bytes = proc.communicate()
    finally:
        unreg()

    rc = proc.returncode
    exit_code = (128 + (-rc)) if rc < 0 else rc
    return ExecFileResult(
        stdout=out_bytes or b"",
        stderr=b"" if merge_stderr else (err_bytes or b""),
        exit_code=exit_code,
        timed_out=timed_out,
        aborted=aborted,
        spawn_error="",
    )

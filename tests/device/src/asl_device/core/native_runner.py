"""Android native binary execution, process deadline control, and SHIM_EMIT_DIR LLVM inspection."""

from __future__ import annotations

import contextlib
import os
import re
import signal
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import IO, Any

from devtools_common.adb_sync import AdbClient
from devtools_common.subprocess_util import shell_quote

from .context import DeviceContext, check_exit_code
from .stats import write_json
from .workspace import DeviceWorkspace

_DECODED_WORD_RE = re.compile(r"(?m)^\s*[0-9a-f]+:\s+[0-9a-f]{8}\s+")
_RAW_SVC_MASK = 0xFFE0001F
_RAW_SVC_VALUE = 0xD4000001


@dataclass(frozen=True)
class PushFile:
    remote: str
    local: str


@dataclass(frozen=True)
class NativeRunSpec:
    files: Sequence[PushFile]
    build_cmd: Callable[[DeviceWorkspace], list[str]]
    lib_config: str = "android_release"
    android_libs: Sequence[str] = field(default_factory=tuple)
    env: Sequence[str] = field(default_factory=tuple)
    emission: bool = False
    mkdir_emit: bool = False
    warn_emit_err: bool = False


def wait_until(proc: subprocess.Popen[Any], deadline_monotonic: float) -> tuple[int, bool]:
    """Wait until deadline; send SIGTERM with 6s grace for CLI cleanup, then SIGKILL."""
    remaining = max(0.0, deadline_monotonic - time.monotonic())
    try:
        rc = proc.wait(timeout=remaining)
        return rc, False
    except subprocess.TimeoutExpired:
        pass
    with contextlib.suppress(OSError):
        proc.send_signal(signal.SIGTERM)
    try:
        rc = proc.wait(timeout=6.0)
        return rc, True
    except subprocess.TimeoutExpired:
        with contextlib.suppress(OSError):
            proc.kill()
        rc = proc.wait()
        return rc, True


def run_with_deadline(
    argv: Sequence[str],
    deadline_monotonic: float,
    *,
    stdout: int | IO[bytes] | None = subprocess.DEVNULL,
    stderr: int | IO[bytes] | None = subprocess.DEVNULL,
    env: Mapping[str, str] | None = None,
) -> tuple[int, bool, str | None]:
    """Spawn a subprocess with stdin=DEVNULL and wait until deadline_monotonic.

    Returns (exit_code, timed_out, spawn_error). When already past the deadline,
    returns (124, True, None) without spawning.
    """
    if deadline_monotonic <= time.monotonic():
        return 124, True, None
    try:
        proc = subprocess.Popen(
            list(argv),
            stdin=subprocess.DEVNULL,
            stdout=stdout,
            stderr=stderr,
            env=dict(env) if env is not None else None,
        )
    except OSError as exc:
        return 1, False, str(exc)
    rc, timed_out = wait_until(proc, deadline_monotonic)
    return (124 if timed_out else rc), timed_out, None


def cleanup_runsc(
    adb: AdbClient,
    cli: str,
    container_id: str,
    *,
    env: Mapping[str, str] | None = None,
    out: IO[bytes] | None = None,
) -> None:
    """Best-effort kill and delete a container after a failed runsc invocation."""
    stream: int | IO[bytes] = out if out is not None else subprocess.DEVNULL
    for op in (["kill", "--all", container_id, "9"], ["delete", container_id]):
        run_with_deadline(
            adb.runsc_argv(cli, *op),
            time.monotonic() + 20.0,
            stdout=stream,
            stderr=stream,
            env=env,
        )


def run_runsc_bundle(
    adb: AdbClient,
    cli: str,
    bundle_dir: str,
    container_id: str,
    *,
    stdout_path: str,
    stderr_path: str,
    deadline_monotonic: float,
    env: Mapping[str, str] | None = None,
    cleanup_log_path: str | None = None,
) -> tuple[list[str], int, bool, str | None]:
    """Run `devtools runsc run --bundle` with deadline enforcement and failed-run cleanup."""
    command = adb.runsc_argv(cli, "run", "--bundle", bundle_dir, container_id)
    if deadline_monotonic <= time.monotonic():
        rc, timed_out, spawn_err = 124, True, None
    else:
        try:
            with open(stdout_path, "wb") as out_fh, open(stderr_path, "wb") as err_fh:
                rc, timed_out, spawn_err = run_with_deadline(
                    command,
                    deadline_monotonic,
                    stdout=out_fh,
                    stderr=err_fh,
                    env=env,
                )
        except OSError as exc:
            rc, timed_out, spawn_err = 1, False, str(exc)
    if rc != 0:
        if cleanup_log_path is not None:
            with open(cleanup_log_path, "wb") as cleanup_fh:
                cleanup_runsc(adb, cli, container_id, env=env, out=cleanup_fh)
        else:
            cleanup_runsc(adb, cli, container_id, env=env)
    return command, rc, timed_out, spawn_err


def _untar_flat_regular_files(archive: str, out_dir: str) -> None:
    with tarfile.open(archive, "r:gz") as tf:
        for member in tf:
            if not member.isfile():
                continue
            extracted = tf.extractfile(member)
            if extracted is None:
                continue
            dst = Path(out_dir, os.path.basename(member.name))
            dst.write_bytes(extracted.read())


def inspect_emission(ctx: DeviceContext, directory: str) -> dict[str, Any]:
    """Require NDK LLVM to decode every emitted word and forbid raw SVC instructions."""
    objcopy = ctx.resolve_data("llvm_objcopy")
    objdump = ctx.resolve_data("llvm_objdump")
    code_paths = sorted(Path(directory).glob("*.code"))
    if not code_paths:
        raise RuntimeError(f"no emitted artifacts in {directory}")

    rows: list[dict[str, Any]] = []
    seen: set[bytes] = set()
    for code_path in code_paths:
        code = code_path.read_bytes()
        if len(code) % 4 != 0:
            raise RuntimeError(
                f"{code_path}: {len(code)} bytes is not a whole number of instructions"
            )
        word_count = len(code) // 4
        rows.append({"file": code_path.name, "instructions": word_count})
        if code in seen:
            continue
        seen.add(code)
        for offset in range(0, len(code), 4):
            (word,) = struct.unpack_from("<I", code, offset)
            if (word & _RAW_SVC_MASK) == _RAW_SVC_VALUE:
                raise RuntimeError(f"{code_path}+{offset:#x}: raw SVC {word:#08x}")

        obj_path = str(code_path.with_suffix(".object"))
        oc = subprocess.run(
            [
                objcopy,
                "--input-target=binary",
                "--output-target=elf64-littleaarch64",
                str(code_path),
                obj_path,
            ],
            stdin=subprocess.DEVNULL,
            check=False,
        )
        if oc.returncode != 0:
            raise RuntimeError(f"llvm-objcopy {code_path} exited with status {oc.returncode}")

        od = subprocess.run(
            [
                objdump,
                "--disassemble-all",
                "--disassemble-zeroes",
                "--section=.data",
                "--triple=aarch64",
                obj_path,
            ],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            check=False,
        )
        stderr_text = od.stderr.decode("utf-8", errors="replace")
        if od.returncode != 0:
            raise RuntimeError(f"llvm-objdump {code_path} ({stderr_text}): exit {od.returncode}")
        if stderr_text:
            raise RuntimeError(f"llvm-objdump {code_path}: {stderr_text}")
        listing = od.stdout.decode("utf-8", errors="replace")
        if "<unknown>" in listing:
            raise RuntimeError(f"{code_path}: LLVM cannot decode an emitted word")
        decoded_words = len(_DECODED_WORD_RE.findall(listing))
        if decoded_words != word_count:
            raise RuntimeError(f"{code_path}: LLVM decoded {decoded_words} of {word_count} words")

    return {
        "llvm_decoded_all_words": True,
        "raw_svc_absent": True,
        "unique_code_blobs": len(seen),
        "rows": rows,
    }


def retrieve_emission(ctx: DeviceContext, ws: DeviceWorkspace, *, inspect: bool) -> None:
    archive = os.path.join(ctx.report, "emission.tar.gz")
    ws.adb.output(
        "shell",
        shell_quote(["tar", "-czf", ws.path("emission.tar.gz"), "-C", ws.path("emission"), "."]),
    )
    ws.pull("emission.tar.gz", archive)
    if not inspect:
        return
    with tempfile.TemporaryDirectory(prefix="shim-emission-") as scratch:
        _untar_flat_regular_files(archive, scratch)
        report = inspect_emission(ctx, scratch)
    write_json(os.path.join(ctx.report, "emission-inspection.json"), report)


def push_and_run_native(ctx: DeviceContext, spec: NativeRunSpec) -> None:
    ctx.record_digests(*(f.local for f in spec.files))
    with DeviceWorkspace.open(ctx) as ws:
        for item in spec.files:
            ws.push(item.local, item.remote)
        if spec.android_libs:
            ws.push_android_libs(ctx, spec.lib_config, *spec.android_libs)
        argv = ["env", f"LD_LIBRARY_PATH={ws.dir}"]
        if spec.emission:
            argv.append(f"SHIM_EMIT_DIR={ws.path('emission')}")
            if spec.mkdir_emit:
                ws.adb.output("shell", "mkdir", ws.path("emission"))
        argv.extend(spec.env)
        argv.extend(ctx.taskset(spec.build_cmd(ws)))
        code = ws.adb.run_logged(argv, os.path.join(ctx.report, "device.log"))
        if spec.emission:
            try:
                retrieve_emission(ctx, ws, inspect=True)
            except Exception as exc:
                if spec.warn_emit_err and code != 0:
                    print(
                        f"warning: retrieve emission after failure (exit {code}): {exc}",
                        file=sys.stderr,
                    )
                    check_exit_code(code)
                raise
    check_exit_code(code)

"""Official Box64 test suite runners (installed APK via runsc, and hosted xta64)."""

from __future__ import annotations

import os
import subprocess
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from devtools_common.adb_core import APP_PACKAGE

from ..core.bazel import bazel_build_outputs, first_target_output, target_outputs
from ..core.context import DeviceContext, check_exit_code
from ..core.native_runner import cleanup_runsc, wait_until
from ..core.rootfs import write_tar_file
from ..core.stats import copy_file, read_json, write_json
from ..runtime.hosted import HostedRun, prepare_hosted

BOX64_BASE_ENV: tuple[str, ...] = ("BOX64_LOG=0", "BOX64_NOBANNER=1", "BOX64_DYNACACHE=0")


@dataclass(frozen=True)
class Box64Test:
    name: str
    program: str
    args: tuple[str, ...]
    reference: str
    env: tuple[str, ...]


@dataclass
class Box64Result:
    name: str
    passed: bool
    exit: int
    reference_match: bool
    timed_out: bool
    seconds: float
    env: tuple[str, ...]

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "name": self.name,
            "passed": self.passed,
            "exit": self.exit,
            "reference_match": self.reference_match,
            "seconds": self.seconds,
        }
        if self.timed_out:
            out["timed_out"] = True
        if self.env:
            out["env"] = list(self.env)
        return out


Box64Executor = Callable[[Box64Test, list[str]], tuple[int, bool, bytes]]


def read_box64_manifest(path: str) -> list[Box64Test]:
    data = read_json(path)
    raw_tests = data.get("tests") or []
    if not raw_tests:
        raise ValueError(f"{path}: Box64 manifest declares no tests")
    tests: list[Box64Test] = []
    for item in raw_tests:
        tests.append(
            Box64Test(
                name=str(item["name"]),
                program=str(item["program"]),
                args=tuple(str(a) for a in (item.get("args") or [])),
                reference=str(item["reference"]),
                env=tuple(str(e) for e in (item.get("env") or [])),
            )
        )
    return tests


def index_box64_data(paths: Sequence[str]) -> dict[str, str]:
    index: dict[str, str] = {}
    for p in paths:
        slash = p.replace("\\", "/")
        for marker in ("/tests/", "/x64lib/"):
            pos = slash.rfind(marker)
            if pos >= 0:
                index[slash[pos + 1 :]] = p
                break
    return index


def collect_box64_files(
    tests: Sequence[Box64Test],
    data_files: Mapping[str, str],
) -> dict[str, str]:
    staged: dict[str, str] = {
        rel: abs_path for rel, abs_path in data_files.items() if rel.startswith("x64lib/")
    }
    for test in tests:
        abs_path = data_files.get(test.program)
        if abs_path is None:
            raise RuntimeError(
                f"{test.name}: missing program {test.program} in @box64_src//:official_tests_data"
            )
        staged[test.program] = abs_path
    return staged


def load_box64_suite(ctx: DeviceContext) -> tuple[str, list[Box64Test], dict[str, str]]:
    manifest_target = "@box64_src//:official_tests_manifest"
    data_target = "@box64_src//:official_tests_data"
    outputs, _ = bazel_build_outputs(ctx, "", manifest_target, data_target)
    manifest_path = first_target_output(outputs, manifest_target)
    tests = read_box64_manifest(manifest_path)
    data_paths = target_outputs(outputs, data_target)
    return manifest_path, tests, index_box64_data(data_paths)


def box64_environment() -> dict[str, str]:
    return {
        k: v for k, v in os.environ.items() if not k.startswith("BOX64_") and k != "INTERPRETER"
    }


def box64_container_id(run_id: str, test_name: str) -> str:
    return f"{run_id}-{test_name.replace('_', '-').lower()}"


def run_box64_tests(
    ctx: DeviceContext,
    label: str,
    tests: Sequence[Box64Test],
    data_files: Mapping[str, str],
    exec_one: Box64Executor,
    post_check: Callable[[list[Box64Result]], None] | None = None,
) -> None:
    results: list[Box64Result] = []
    for test in tests:
        ref_path = data_files.get(test.reference)
        if ref_path is None:
            raise RuntimeError(
                f"{test.name}: missing reference {test.reference} in @box64_src//:official_tests_data"
            )
        reference = Path(ref_path).read_bytes()
        env = [*BOX64_BASE_ENV, *test.env]
        started = time.monotonic()
        rc, timed_out, stdout = exec_one(test, env)
        elapsed = time.monotonic() - started
        match = stdout == reference
        ok_run = rc == 0 and not timed_out and match
        print(f"{test.name:<28s} exit={rc} ref={str(match).lower()} {elapsed:.2f}s")
        results.append(
            Box64Result(
                name=test.name,
                passed=ok_run,
                exit=rc,
                reference_match=match,
                timed_out=timed_out,
                seconds=elapsed,
                env=test.env,
            )
        )
    if post_check is not None:
        post_check(results)
    passed = sum(1 for r in results if r.passed)
    write_json(
        os.path.join(ctx.report, "summary.json"),
        {
            "passed": passed,
            "total": len(results),
            "tests": [r.to_json() for r in results],
        },
    )
    print(f"{label}: {passed}/{len(results)} passed; results: {ctx.report}")
    if passed != len(results):
        check_exit_code(1)


def _stage_box64(
    ctx: DeviceContext,
    tests: Sequence[Box64Test],
    data_files: Mapping[str, str],
) -> tuple[str, str]:
    adb = ctx.new_adb()
    try:
        home = adb.run_as(APP_PACKAGE, "pwd")
    except Exception as exc:
        raise RuntimeError(f"the product APK must be installed: {exc}") from exc
    run_id = f"box64-{int(time.time())}"
    private = f"files/{run_id}"
    root = f"{home}/{private}"

    staged = collect_box64_files(tests, data_files)
    uid, gid = adb.owner("run-as", APP_PACKAGE)
    archive = os.path.join(ctx.report, "inputs.tar")
    write_tar_file(archive, uid, gid, lambda b: b.add_mapped_files("box64", staged))
    remote = f"/data/local/tmp/{run_id}.tar"
    try:
        adb.output("push", archive, remote)
        try:
            dirs = [
                f"{private}/{d}"
                for d in ("build", "proc", "sys", "dev", "tmp", "var/cache", "home")
            ]
            adb.run_as(APP_PACKAGE, "mkdir", "-p", *dirs)
            adb.run_as(APP_PACKAGE, "tar", "xf", remote, "-C", private)
        finally:
            try:
                adb.output("shell", "rm", "-f", remote)
            except Exception:
                pass
    finally:
        if os.path.exists(archive):
            os.remove(archive)
    adb.start_activity(APP_PACKAGE, f"{APP_PACKAGE}.MainActivity")
    return root, run_id


def _execute_box64_runsc(
    ctx: DeviceContext,
    root: str,
    run_id: str,
    tests: Sequence[Box64Test],
    data_files: Mapping[str, str],
) -> None:
    adb = ctx.new_adb()
    cli = ctx.cli()
    logs_root = os.path.join(ctx.report, "logs")

    def _exec_one(test: Box64Test, box_env: list[str]) -> tuple[int, bool, bytes]:
        test_dir = os.path.join(logs_root, test.name)
        os.makedirs(test_dir, exist_ok=True)
        spec = {
            "ociVersion": "1.0.2",
            "hostname": "rosetta",
            "root": {"path": root},
            "process": {
                "args": [f"/box64/{test.program}", *test.args],
                "env": ["PATH=/bin", "HOME=/home", *box_env],
                "cwd": "/build",
            },
            "mounts": [
                {"destination": "/proc", "type": "proc"},
                {"destination": "/sys", "type": "sysfs"},
                {"destination": "/dev", "type": "devtmpfs"},
                {"destination": "/tmp", "type": "tmpfs"},
            ],
        }
        write_json(os.path.join(test_dir, "config.json"), spec)
        cid = box64_container_id(run_id, test.name)
        argv = adb.runsc_argv(cli, "run", "--bundle", test_dir, cid)
        clean_env = box64_environment()
        stdout_path = os.path.join(test_dir, "stdout")
        stderr_path = os.path.join(test_dir, "stderr")
        rc = 1
        timed_out = False
        try:
            with open(stdout_path, "wb") as out_fh, open(stderr_path, "wb") as err_fh:
                proc = subprocess.Popen(
                    argv,
                    stdin=subprocess.DEVNULL,
                    stdout=out_fh,
                    stderr=err_fh,
                    env=clean_env,
                )
                rc, timed_out = wait_until(proc, time.monotonic() + 600.0)
                if timed_out:
                    rc = 124
        except OSError as exc:
            Path(stdout_path).write_bytes(b"")
            Path(stderr_path).write_text(str(exc), encoding="utf-8")
        if rc != 0:
            cleanup_runsc(adb, cli, cid, env=clean_env)
        return rc, timed_out, Path(stdout_path).read_bytes()

    def _post_check(results: list[Box64Result]) -> None:
        argv = adb.runsc_argv(cli, "list", "--quiet")
        res = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, check=False)
        if res.returncode != 0:
            raise RuntimeError(f"runsc list exited with status {res.returncode}")
        leaked = set(res.stdout.decode("utf-8", errors="replace").splitlines())
        for item in results:
            if box64_container_id(run_id, item.name) in leaked:
                item.passed = False

    run_box64_tests(ctx, "Box64", tests, data_files, _exec_one, _post_check)


def run_box64(ctx: DeviceContext, *, list_only: bool) -> None:
    manifest_src, tests, data_files = load_box64_suite(ctx)
    manifest_dst = os.path.join(ctx.report, "manifest.json")
    copy_file(manifest_src, manifest_dst, 0o644)
    if list_only:
        for test in tests:
            print(test.name)
        print(f"{len(tests)} upstream tests; manifest: {manifest_dst}")
        return
    if not ctx.serial:
        raise ValueError("--serial is required: runsc connects to that device")
    root, run_id = _stage_box64(ctx, tests, data_files)
    _execute_box64_runsc(ctx, root, run_id, tests, data_files)


def run_box64_suite(
    ctx: DeviceContext,
    *,
    rootfs: str,
    manifest: str,
    timeout_sec: float,
) -> None:
    if not rootfs:
        raise ValueError("box64-suite requires --rootfs")
    _, tests, data_files = load_box64_suite(ctx)
    if manifest:
        tests = read_box64_manifest(ctx.path(manifest))
    with prepare_hosted(ctx, ctx.path(rootfs)) as session:

        def _exec_one(test: Box64Test, box_env: list[str]) -> tuple[int, bool, bytes]:
            report = os.path.join(ctx.report, test.name)
            code = session.run(
                report,
                HostedRun(
                    data=f"data-{test.name}",
                    environment=["BOX64_LD_LIBRARY_PATH=/box64/x64lib", *box_env],
                    timeout_sec=timeout_sec,
                    argv=["/boot", f"/box64/{test.program}", *test.args],
                ),
            )
            stdout_path = Path(report, "guest.stdout")
            stdout = stdout_path.read_bytes() if stdout_path.is_file() else b""
            return code, False, stdout

        run_box64_tests(ctx, "Box64 hosted", tests, data_files, _exec_one)

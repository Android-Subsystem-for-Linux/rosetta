"""Official Box64 test suite runners (installed APK via runsc, and hosted xta64)."""

from __future__ import annotations

import os
import subprocess
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import contextmanager, suppress
from dataclasses import dataclass, field
from pathlib import Path

from ..core.bazel import bazel_build_outputs, first_target_output, target_outputs
from ..core.context import APP_PACKAGE, APP_TARGET, DeviceContext, check_exit_code
from ..core.native_runner import run_runsc_bundle
from ..core.rootfs import write_tar_file
from ..core.stats import OMIT_EMPTY, JsonModel, read_json, write_json
from ..runtime.hosted import HostedRun, prepare_hosted

BOX64_BASE_ENV: tuple[str, ...] = ("BOX64_LOG=0", "BOX64_NOBANNER=1", "BOX64_DYNACACHE=0")
SIGNAL_YMM_TARGET = "//guest/xta64/linux/tests/guest:signal-ymm"
SIGNAL_YMM_PROGRAM = "probes/signal-ymm"


@dataclass(frozen=True)
class Box64Test:
    name: str
    program: str
    args: tuple[str, ...]
    reference: str
    env: tuple[str, ...]
    expected_exit: int = 0
    expected_stdout: bytes | None = None


SIGNAL_YMM_TEST = Box64Test(
    name="xta64_signal_ymm",
    program=SIGNAL_YMM_PROGRAM,
    args=(),
    reference="",
    env=(),
    expected_exit=40,
    expected_stdout=b"xta64 signal ymm: ok\n",
)


@dataclass
class Box64Result(JsonModel):
    name: str
    passed: bool
    exit: int
    reference_match: bool
    timed_out: bool = field(metadata=OMIT_EMPTY)
    seconds: float
    env: tuple[str, ...] = field(metadata=OMIT_EMPTY)


Box64Executor = Callable[[Box64Test, list[str]], tuple[int, bool, bytes]]


def read_box64_manifest(path: str) -> list[Box64Test]:
    data = read_json(path)
    raw_tests = data.get("tests") or []
    if not raw_tests:
        raise ValueError(f"{path}: Box64 manifest declares no tests")
    return [
        Box64Test(
            name=str(item["name"]),
            program=str(item["program"]),
            args=tuple(str(a) for a in (item.get("args") or [])),
            reference=str(item.get("reference") or ""),
            env=tuple(str(e) for e in (item.get("env") or [])),
            expected_exit=int(item.get("expected_exit", 0)),
            expected_stdout=(
                str(item["expected_stdout"]).encode("utf-8")
                if "expected_stdout" in item and item["expected_stdout"] is not None
                else None
            ),
        )
        for item in raw_tests
    ]


def _serialize_box64_test(test: Box64Test) -> dict[str, object]:
    entry: dict[str, object] = {
        "name": test.name,
        "program": test.program,
        "args": list(test.args),
        "reference": test.reference,
        "env": list(test.env),
    }
    if test.expected_exit != 0:
        entry["expected_exit"] = test.expected_exit
    if test.expected_stdout is not None:
        entry["expected_stdout"] = test.expected_stdout.decode("utf-8")
    return entry


def index_box64_data(paths: Sequence[str]) -> dict[str, str]:
    index: dict[str, str] = {}
    for p in paths:
        slash = p.replace("\\", "/")
        for marker in ("/tests/", "/x64lib/", "/tests32/", "/x86lib/"):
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
        rel: abs_path
        for rel, abs_path in data_files.items()
        if rel.startswith(("x64lib/", "x86lib/")) or rel.endswith(".so")
    }
    for test in tests:
        abs_path = data_files.get(test.program)
        if abs_path is None:
            raise RuntimeError(
                f"{test.name}: missing program {test.program} in Box64 official test data"
            )
        staged[test.program] = abs_path
    return staged


def box64_suite_specs(arch: str = "64") -> list[tuple[str, str]]:
    specs: list[tuple[str, str]] = []
    if arch in ("64", "all"):
        specs.append(("@box64_src//:official_tests_manifest", "@box64_src//:official_tests_data"))
    if arch in ("32", "all"):
        specs.append(
            ("@box64_src//:official_tests32_manifest", "@box64_src//:official_tests32_data")
        )
    if not specs:
        raise ValueError(f"unsupported Box64 arch: {arch!r}")
    return specs


def load_box64_suite(
    ctx: DeviceContext,
    *,
    arch: str = "64",
) -> tuple[list[str], list[Box64Test], dict[str, str]]:
    specs = box64_suite_specs(arch)
    targets = [target for pair in specs for target in pair]
    include_signal_ymm = arch in ("64", "all")
    if include_signal_ymm:
        targets.append(SIGNAL_YMM_TARGET)
    outputs, _ = bazel_build_outputs(ctx, "", *targets)
    manifest_paths: list[str] = []
    tests: list[Box64Test] = []
    data_paths: list[str] = []
    for manifest_target, data_target in specs:
        manifest_path = first_target_output(outputs, manifest_target)
        manifest_paths.append(manifest_path)
        tests.extend(read_box64_manifest(manifest_path))
        data_paths.extend(target_outputs(outputs, data_target))
    data_files = index_box64_data(data_paths)
    if include_signal_ymm:
        data_files[SIGNAL_YMM_PROGRAM] = first_target_output(outputs, SIGNAL_YMM_TARGET)
        tests.append(SIGNAL_YMM_TEST)
    return manifest_paths, tests, data_files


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
        if test.expected_stdout is not None:
            reference = test.expected_stdout
        else:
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
        ok_run = rc == test.expected_exit and not timed_out and match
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
        {"passed": passed, "total": len(results), "tests": results},
    )
    print(f"{label}: {passed}/{len(results)} passed; results: {ctx.report}")
    if passed != len(results):
        check_exit_code(1)


@contextmanager
def _staged_box64(
    ctx: DeviceContext,
    tests: Sequence[Box64Test],
    data_files: Mapping[str, str],
) -> Iterator[tuple[str, str]]:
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
    staging_created = False
    try:
        try:
            adb.output("push", archive, remote)
            try:
                dirs = [
                    f"{private}/{d}"
                    for d in ("build", "proc", "sys", "dev", "tmp", "var/cache", "home")
                ]
                adb.run_as(APP_PACKAGE, "mkdir", "-p", *dirs)
                staging_created = True
                adb.run_as(APP_PACKAGE, "tar", "xf", remote, "-C", private)
            finally:
                with suppress(Exception):
                    adb.output("shell", "rm", "-f", remote)
        finally:
            if os.path.exists(archive):
                os.remove(archive)
        adb.start_main_activity(APP_TARGET.main_activity_component)
        yield root, run_id
    finally:
        if staging_created:
            with suppress(Exception):
                adb.run_as(APP_PACKAGE, "rm", "-rf", private)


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
        clean_env = box64_environment()
        stdout_path = os.path.join(test_dir, "stdout")
        stderr_path = os.path.join(test_dir, "stderr")
        _, rc, timed_out, spawn_err = run_runsc_bundle(
            adb,
            cli,
            test_dir,
            cid,
            stdout_path=stdout_path,
            stderr_path=stderr_path,
            deadline_monotonic=time.monotonic() + 600.0,
            env=clean_env,
        )
        if spawn_err is not None:
            Path(stderr_path).write_text(spawn_err, encoding="utf-8")
        stdout_bytes = Path(stdout_path).read_bytes() if os.path.isfile(stdout_path) else b""
        return rc, timed_out, stdout_bytes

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


def run_box64(ctx: DeviceContext, *, arch: str = "64", list_only: bool) -> None:
    _, tests, data_files = load_box64_suite(ctx, arch=arch)
    manifest_dst = os.path.join(ctx.report, "manifest.json")
    write_json(manifest_dst, {"tests": [_serialize_box64_test(t) for t in tests]})
    if list_only:
        for test in tests:
            print(test.name)
        print(f"{len(tests)} tests; manifest: {manifest_dst}")
        return
    if not ctx.serial:
        raise ValueError("--serial is required: runsc connects to that device")
    with _staged_box64(ctx, tests, data_files) as (root, run_id):
        _execute_box64_runsc(ctx, root, run_id, tests, data_files)


def run_box64_suite(
    ctx: DeviceContext,
    *,
    rootfs: str,
    arch: str = "64",
    manifest: str,
    timeout_sec: float,
) -> None:
    if not rootfs:
        raise ValueError("box64-suite requires --rootfs")
    rootfs_abs = ctx.path(rootfs)
    _, tests, data_files = load_box64_suite(ctx, arch=arch)
    if manifest:
        tests = read_box64_manifest(ctx.path(manifest))
    with prepare_hosted(ctx, rootfs_abs) as session:

        def _exec_one(test: Box64Test, box_env: list[str]) -> tuple[int, bool, bytes]:
            report = os.path.join(ctx.report, test.name)
            lib_dir = "/box64/x86lib" if test.program.startswith("tests32/") else "/box64/x64lib"
            guest_prog = f"/box64/{test.program}"
            if (
                test.program == SIGNAL_YMM_PROGRAM
                and not os.path.isfile(os.path.join(rootfs_abs, "box64", test.program))
                and os.path.isfile(os.path.join(rootfs_abs, "signal-ymm"))
            ):
                guest_prog = "/signal-ymm"
            code = session.run(
                report,
                HostedRun(
                    data=f"data-{test.name}",
                    environment=[f"BOX64_LD_LIBRARY_PATH={lib_dir}", *box_env],
                    timeout_sec=timeout_sec,
                    argv=["/boot", guest_prog, *test.args],
                ),
            )
            stdout_path = Path(report, "guest.stdout")
            stdout = stdout_path.read_bytes() if stdout_path.is_file() else b""
            return code, False, stdout

        run_box64_tests(ctx, "Box64 hosted", tests, data_files, _exec_one)

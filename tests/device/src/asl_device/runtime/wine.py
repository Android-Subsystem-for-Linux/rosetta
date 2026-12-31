"""End-to-end native ARM64 Wine 11 container test runner."""

from __future__ import annotations

import json
import os
import re
import sys
from pathlib import Path
from typing import Any

from ..core.bazel import bazel_build_outputs, first_target_output
from ..core.context import APP_TARGET, DeviceContext
from ..core.docker import DockerClient
from ..core.rootfs import TarArchiveBuilder, build_tar_bytes
from ..core.stats import write_json

WINE_IMAGE_DEFAULT = "rosetta-wine:latest"
_TARGET_SMOKE_X64 = "//guest/xta64/wine:smoke_x64"
_TARGET_SMOKE_X86 = "//guest/xta64/wine:smoke_x86"
_TARGET_PROBE_X64 = "//tests/wine:wine_stack_probe_x64"
_TARGET_PROBE_X86 = "//tests/wine:wine_stack_probe_x86"
_TARGET_NTDLL_TEST_X64 = "//tests/wine:ntdll_test_x64"
_TARGET_NTDLL_TEST_X86 = "//tests/wine:ntdll_test_x86"
_TARGET_WINETEST_KNOWN = "//tests/wine:winetest_known.json"
_GUEST_TEST_DIR = "/opt/asl-wine/tests"
_VALID_WINETEST_STATUSES = frozenset(
    {"pass", "pass_known_failures", "known_blocked_upstream", "fail"}
)
_BUILTIN_ID_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,63}")
_CUSTOM_ID_HEX_RE = re.compile(r"[0-9a-f]{16}")
_REQUIRED_SUMMARY_KEYS = (
    "wine_version",
    "vulkan_version",
    "dxvk_profile",
    "vkd3d_enabled",
    "ntsync_device",
    "wineserver_ntsync_fd",
    "emulator_x64_verified",
    "emulator_x86_verified",
    "smoke_x64",
    "smoke_x86",
    "mono_x64",
    "mono_x86",
    "probes_x64",
    "probes_x86",
    "winetest_x64",
    "winetest_x86",
    "failed_checks",
)


def _is_valid_vulkan_driver_spec(spec: str) -> bool:
    if not spec or "\x00" in spec:
        return False
    if spec == "system":
        return True
    if spec.startswith("builtin:"):
        return _BUILTIN_ID_RE.fullmatch(spec.removeprefix("builtin:")) is not None
    if spec.startswith("custom:"):
        return _CUSTOM_ID_HEX_RE.fullmatch(spec.removeprefix("custom:")) is not None
    if not spec.startswith("/") or spec.endswith("/"):
        return False
    parts = spec.split("/")
    if any(part == ".." for part in parts):
        return False
    last = parts[-1]
    return bool(last) and last != "."


def _validate_winetest_entry(key: str, item: dict[str, Any]) -> None:
    module = item.get("module")
    status = item.get("status")
    if status not in _VALID_WINETEST_STATUSES:
        raise ValueError(
            f"wine selftest JSON {key} module {module!r} has invalid status {status!r}"
        )
    if status == "known_blocked_upstream":
        if item.get("summary_found") is not False:
            raise ValueError(
                f"wine selftest JSON {key} module {module!r} marked known_blocked_upstream "
                "must not have summary_found=true"
            )
        if item.get("timed_out") is not False:
            raise ValueError(
                f"wine selftest JSON {key} module {module!r} marked known_blocked_upstream "
                "must not have timed_out=true"
            )
        if item.get("over_budget_rules"):
            raise ValueError(
                f"wine selftest JSON {key} module {module!r} marked known_blocked_upstream "
                "must not have over_budget_rules"
            )
        max_unknown = item.get("blocked_max_unknown_failures")
        unknown = item.get("unknown_failures_count")
        if not isinstance(max_unknown, int) or isinstance(max_unknown, bool) or max_unknown < 0:
            raise ValueError(
                f"wine selftest JSON {key} module {module!r} marked known_blocked_upstream "
                f"requires non-negative int blocked_max_unknown_failures, got {max_unknown!r}"
            )
        if (
            not isinstance(unknown, int)
            or isinstance(unknown, bool)
            or unknown < 0
            or unknown > max_unknown
        ):
            raise ValueError(
                f"wine selftest JSON {key} module {module!r} marked known_blocked_upstream "
                f"has unknown_failures_count={unknown!r} exceeding budget {max_unknown}"
            )
    elif status in {"pass", "pass_known_failures"}:
        if item.get("summary_found") is not True or item.get("timed_out") is not False:
            raise ValueError(
                f"wine selftest JSON {key} module {module!r} status {status!r} "
                "requires summary_found=true and timed_out=false"
            )
        if item.get("unknown_failures_count") != 0:
            raise ValueError(
                f"wine selftest JSON {key} module {module!r} status {status!r} "
                f"must have unknown_failures_count=0, got {item.get('unknown_failures_count')!r}"
            )


def parse_wine_selftest_json(stdout: str) -> dict[str, Any]:
    """Extract and validate the final summary JSON line emitted by asl-wine-selftest."""
    for line in reversed(stdout.splitlines()):
        stripped = line.strip()
        if not (stripped.startswith("{") and stripped.endswith("}")):
            continue
        parsed = json.loads(stripped)
        if not isinstance(parsed, dict):
            continue
        missing = [key for key in _REQUIRED_SUMMARY_KEYS if key not in parsed]
        if missing:
            raise ValueError(f"wine selftest JSON missing required keys: {', '.join(missing)}")
        if not isinstance(parsed["failed_checks"], list):
            raise ValueError("wine selftest JSON field 'failed_checks' must be a list")
        for key in ("winetest_x64", "winetest_x86"):
            if not isinstance(parsed[key], list):
                raise ValueError(f"wine selftest JSON field {key!r} must be a list")
            for item in parsed[key]:
                if not isinstance(item, dict):
                    raise ValueError(f"wine selftest JSON {key} entry must be an object")
                _validate_winetest_entry(key, item)
        return parsed
    raise ValueError(f"wine selftest produced no summary JSON line; stdout=\n{stdout}")


def _format_summary_table(summary: dict[str, Any]) -> str:
    lines = [
        f"Wine: {summary['wine_version']} | Vulkan: {summary['vulkan_version']} | "
        f"DXVK: {summary['dxvk_profile']} | VKD3D: {summary['vkd3d_enabled']}",
        f"/dev/ntsync: {summary['ntsync_device']} (wineserver fd: {summary['wineserver_ntsync_fd']})",
        f"Emulators: x64={summary['emulator_x64_verified']} x86={summary['emulator_x86_verified']}",
        f"Smoke: x64={summary['smoke_x64']} x86={summary['smoke_x86']}",
    ]
    for arch in ("x64", "x86"):
        mono = summary.get(f"mono_{arch}")
        if isinstance(mono, dict):
            lines.append(
                f"Mono ({arch}): {mono.get('status')} clr={mono.get('clr')} "
                f"seh={mono.get('seh_ok')} gc={mono.get('gc_ok')} sync={mono.get('sync_ok')}"
            )
        else:
            lines.append(f"Mono ({arch}): missing")
        probes = summary.get(f"probes_{arch}")
        if isinstance(probes, list):
            for item in probes:
                if not isinstance(item, dict):
                    continue
                extra = ""
                if item.get("reason"):
                    extra = f" reason={item['reason']}"
                elif item.get("device_name"):
                    extra = f" device={item['device_name']} api={item.get('api_version')}"
                elif item.get("driver"):
                    extra = f" driver={item['driver']} create_hr={item.get('create_hr')}"
                elif "rgba" in item:
                    extra = f" rgba={item['rgba']} device_hr={item.get('device_hr')}"
                elif "ready_state" in item:
                    extra = f" ready_state={item['ready_state']} xul={item.get('xul_loaded')}"
                lines.append(f"Probe ({arch}) {item.get('check')}: {item.get('status')}{extra}")
        winetests = summary.get(f"winetest_{arch}")
        if isinstance(winetests, list):
            for item in winetests:
                if not isinstance(item, dict):
                    continue
                extra = (
                    f" executed={item.get('executed')} todo={item.get('todo')} "
                    f"flaky={item.get('flaky')} failures={item.get('failures')} "
                    f"skipped={item.get('skipped')}"
                )
                if item.get("known_failures_count"):
                    extra += f" known_failures={item['known_failures_count']}"
                if item.get("unknown_failures_count"):
                    extra += f" unknown_failures={item['unknown_failures_count']}"
                if item.get("blocked_reason"):
                    extra += f" blocked_reason={item['blocked_reason']}"
                if item.get("timed_out"):
                    extra += " TIMEOUT"
                lines.append(
                    f"Winetest ({arch}) ntdll:{item.get('module')}: {item.get('status')}{extra}"
                )
    if summary["failed_checks"]:
        lines.append(f"Failed checks: {', '.join(str(x) for x in summary['failed_checks'])}")
    return "\n".join(lines)


def _build_guest_exes(ctx: DeviceContext) -> dict[str, str]:
    selftest_path = Path(ctx.root, "tests", "images", "compat", "wine", "asl-wine-selftest")
    if not selftest_path.is_file():
        raise FileNotFoundError(f"missing wine selftest script: {selftest_path}")
    targets = (
        _TARGET_SMOKE_X64,
        _TARGET_SMOKE_X86,
        _TARGET_PROBE_X64,
        _TARGET_PROBE_X86,
        _TARGET_NTDLL_TEST_X64,
        _TARGET_NTDLL_TEST_X86,
        _TARGET_WINETEST_KNOWN,
    )
    outputs, _ = bazel_build_outputs(ctx, "", *targets)
    return {
        "asl-wine-selftest": str(selftest_path),
        "smoke_x64.exe": first_target_output(outputs, _TARGET_SMOKE_X64),
        "smoke_x86.exe": first_target_output(outputs, _TARGET_SMOKE_X86),
        "wine_stack_probe_x64.exe": first_target_output(outputs, _TARGET_PROBE_X64),
        "wine_stack_probe_x86.exe": first_target_output(outputs, _TARGET_PROBE_X86),
        "ntdll_test_x64.exe": first_target_output(outputs, _TARGET_NTDLL_TEST_X64),
        "ntdll_test_x86.exe": first_target_output(outputs, _TARGET_NTDLL_TEST_X86),
        "winetest_known.json": first_target_output(outputs, _TARGET_WINETEST_KNOWN),
    }


def _check_image_exists(docker: DockerClient, image: str) -> None:
    if not docker.image_exists(image):
        raise RuntimeError(
            f"container image {image!r} is not present on the device.\n"
            "Build it first via:\n"
            "  bazel run --config=rbe_run //devtools/python/cli:devtools -- --device <SERIAL> docker\n"
            f"  docker --context asl build -t {image} tests/images/compat/wine"
        )


def run_wine(
    ctx: DeviceContext,
    *,
    image: str,
    dxvk: str,
    vkd3d: str,
    skip_graphics: bool,
    vulkan_driver: str = "",
    timeout_sec: float,
) -> None:
    """Build Win32 smoke/probe PEs via Bazel and run asl-wine-selftest inside the Wine image."""
    if vulkan_driver and skip_graphics:
        raise ValueError("--vulkan-driver cannot be combined with --skip-graphics")
    if vulkan_driver and not _is_valid_vulkan_driver_spec(vulkan_driver):
        raise ValueError(
            "--vulkan-driver must be 'system', 'builtin:<id>', 'custom:<hex16>', "
            "or an absolute host file path"
        )
    exes = _build_guest_exes(ctx)
    labels: dict[str, str] = {
        "dev.asl.audio": "true",
        "dev.asl.graphics": "false" if skip_graphics else "true",
    }
    if not skip_graphics and vulkan_driver:
        labels["dev.asl.graphics.vulkan-driver"] = vulkan_driver
    env = [
        f"ASL_WINE_DXVK={dxvk}",
        f"ASL_WINE_VKD3D={vkd3d}",
    ]
    if skip_graphics:
        env.append("ASL_WINE_SKIP_GRAPHICS=1")

    adb = ctx.new_adb()
    with DockerClient.connect(ctx.serial, adb_bin=adb.adb_bin) as docker:
        adb.ensure_screen_awake()
        adb.start_main_activity(APP_TARGET.main_activity_component)
        _check_image_exists(docker, image)

        cid = docker.create_container(
            image,
            [f"{_GUEST_TEST_DIR}/asl-wine-selftest"],
            labels=labels,
            env=env,
        )
        try:

            def _add_exes(builder: TarArchiveBuilder) -> None:
                for name, path in sorted(exes.items()):
                    mode = 0o755 if name.endswith(".exe") or name == "asl-wine-selftest" else 0o644
                    builder.add_file(name, path, mode=mode)

            tar_bytes = build_tar_bytes(0, 0, _add_exes)
            docker.put_archive(cid, _GUEST_TEST_DIR, tar_bytes)
            docker.start_container(cid)
            exit_code = docker.wait_container(cid, timeout=timeout_sec)
            stdout, stderr = docker.container_logs(cid, timeout=60.0)
        finally:
            docker.remove_container(cid)

    Path(ctx.report, "stdout.log").write_text(stdout, encoding="utf-8")
    Path(ctx.report, "stderr.log").write_text(stderr, encoding="utf-8")
    if stderr.strip():
        print(stderr.strip(), file=sys.stderr)

    summary = parse_wine_selftest_json(stdout)
    summary["container_exit_code"] = exit_code
    summary["image"] = image
    summary["vulkan_driver"] = vulkan_driver or "system"
    write_json(os.path.join(ctx.report, "summary.json"), summary)
    print(_format_summary_table(summary))

    failed = summary["failed_checks"]
    if exit_code != 0 or failed:
        raise RuntimeError(
            f"wine selftest failed (exit={exit_code}, failed_checks={failed}); "
            f"see {ctx.report}/stdout.log and {ctx.report}/stderr.log"
        )

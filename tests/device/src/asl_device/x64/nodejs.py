"""End-to-end official dynamic Node.js x64 (linux/amd64) container test runner."""

from __future__ import annotations

import json
import os
import re
import sys
from collections.abc import Sequence
from pathlib import Path
from typing import Any

from ..core.context import APP_TARGET, DeviceContext
from ..core.docker import DockerClient
from ..core.rootfs import TarArchiveBuilder, build_tar_bytes
from ..core.stats import write_json
from .nodejs_selftest import NODEJS_SELFTEST_MJS

NODEJS_X64_DEFAULT_IMAGES: tuple[str, ...] = ("node:20-slim", "node:26-slim")
NODEJS_X64_PLATFORM = "linux/amd64"
_GUEST_SCRIPT_DIR = "/tmp"
_GUEST_SCRIPT_NAME = "asl_node_x64_selftest.mjs"
_REQUIRED_CHECKS: tuple[str, ...] = (
    "version_and_arch",
    "compute",
    "wasm",
    "worker_threads",
    "crypto",
    "https_loopback",
)
_SAFE_DIR_RE = re.compile(r"[^a-zA-Z0-9._-]+")


def parse_nodejs_selftest_json(
    stdout: str,
    *,
    expect_external_https: bool = False,
) -> dict[str, Any]:
    """Extract and validate the final summary JSON line emitted by the Node.js x64 selftest."""
    for line in reversed(stdout.splitlines()):
        stripped = line.strip()
        if not (stripped.startswith("{") and stripped.endswith("}")):
            continue
        parsed = json.loads(stripped)
        if not isinstance(parsed, dict):
            continue
        for key in ("node_version", "arch", "platform", "checks", "failed_checks"):
            if key not in parsed:
                raise ValueError(f"nodejs-x64 JSON missing required key {key!r}")
        if not isinstance(parsed["checks"], dict) or not isinstance(parsed["failed_checks"], list):
            raise ValueError("nodejs-x64 JSON fields 'checks' / 'failed_checks' have invalid types")
        required = list(_REQUIRED_CHECKS)
        if expect_external_https:
            required.append("https_external")
        missing_checks = [name for name in required if name not in parsed["checks"]]
        if missing_checks:
            raise ValueError(f"nodejs-x64 JSON missing checks: {', '.join(missing_checks)}")
        return parsed
    raise ValueError(f"nodejs-x64 selftest produced no summary JSON line; stdout=\n{stdout}")


def _ensure_amd64_image(docker: DockerClient, image: str, *, pull: bool) -> dict[str, Any]:
    info = docker.inspect_image(image)
    arch = str(info.get("Architecture", "")) if info is not None else ""
    if info is not None and arch == "amd64":
        return info
    if pull:
        print(f"nodejs-x64: pulling {image} ({NODEJS_X64_PLATFORM})...", file=sys.stderr)
        docker.pull_image(image, platform=NODEJS_X64_PLATFORM, timeout=600.0)
        info = docker.inspect_image(image)
        arch = str(info.get("Architecture", "")) if info is not None else ""
        if info is not None and arch == "amd64":
            return info
        raise RuntimeError(
            f"pulled {image!r} with platform={NODEJS_X64_PLATFORM}, "
            f"but daemon reports Architecture={arch!r}"
        )
    reason = (
        f"cached with Architecture={arch!r} (need 'amd64')"
        if info is not None
        else "not present on device"
    )
    raise RuntimeError(
        f"linux/amd64 image {image!r} is {reason}.\n"
        "Pull it first via:\n"
        "  bazel run --config=rbe_run //devtools/python/cli:devtools -- --device <SERIAL> docker\n"
        f"  docker --context asl pull --platform {NODEJS_X64_PLATFORM} {image}\n"
        "Or re-run with `--pull` to pull through the in-process engine bridge."
    )


def _run_one_nodejs_image(
    ctx: DeviceContext,
    docker: DockerClient,
    image: str,
    *,
    pull: bool,
    https_url: str,
    env_vars: Sequence[str],
    timeout_sec: float,
) -> dict[str, Any]:
    info = _ensure_amd64_image(docker, image, pull=pull)
    env = list(env_vars)
    if https_url:
        env.append(f"ASL_NODE_HTTPS_URL={https_url}")
    cid = docker.create_container(
        image,
        ["node", f"{_GUEST_SCRIPT_DIR}/{_GUEST_SCRIPT_NAME}"],
        env=env,
        platform=NODEJS_X64_PLATFORM,
    )
    try:

        def _add_script(builder: TarArchiveBuilder) -> None:
            builder.add_bytes(_GUEST_SCRIPT_NAME, NODEJS_SELFTEST_MJS.encode("utf-8"), mode=0o644)

        docker.put_archive(cid, _GUEST_SCRIPT_DIR, build_tar_bytes(0, 0, _add_script))
        docker.start_container(cid)
        exit_code = docker.wait_container(cid, timeout=timeout_sec)
        stdout, stderr = docker.container_logs(cid, timeout=60.0)
    finally:
        docker.remove_container(cid)

    slug = _SAFE_DIR_RE.sub("_", image).strip("_") or "image"
    image_dir = Path(ctx.report, slug)
    image_dir.mkdir(parents=True, exist_ok=True)
    (image_dir / "stdout.log").write_text(stdout, encoding="utf-8")
    (image_dir / "stderr.log").write_text(stderr, encoding="utf-8")
    if stderr.strip():
        print(f"[{image}] stderr:\n{stderr.strip()}", file=sys.stderr)

    summary = parse_nodejs_selftest_json(stdout, expect_external_https=bool(https_url))
    summary["image"] = image
    summary["image_id"] = str(info.get("Id", ""))
    summary["image_arch"] = str(info.get("Architecture", ""))
    summary["container_exit_code"] = exit_code
    passed_checks = [
        name
        for name, detail in summary["checks"].items()
        if isinstance(detail, dict) and detail.get("status") == "pass"
    ]
    failed = list(summary["failed_checks"])
    if summary["arch"] != "x64":
        failed.append(f"arch={summary['arch']}")
    if summary["platform"] != "linux":
        failed.append(f"platform={summary['platform']}")
    summary["passed"] = (
        exit_code == 0 and not failed and len(passed_checks) == len(summary["checks"])
    )
    print(
        f"Node.js x64 [{image}] {summary['node_version']} "
        f"(arch={summary['arch']} v8={summary.get('v8_version', '')}): "
        f"{len(passed_checks)}/{len(summary['checks'])} checks passed (exit={exit_code})"
    )
    return summary


def run_nodejs_x64(
    ctx: DeviceContext,
    *,
    images: Sequence[str],
    pull: bool,
    https_url: str,
    env_vars: Sequence[str],
    timeout_sec: float,
) -> None:
    """Run official dynamic Node.js x64 (linux/amd64) verification across one or more images."""
    if https_url and not https_url.startswith("https://"):
        raise ValueError("--https-url must start with 'https://'")
    target_images = tuple(images) if images else NODEJS_X64_DEFAULT_IMAGES
    adb = ctx.new_adb()
    with DockerClient.connect(ctx.serial, adb_bin=adb.adb_bin) as docker:
        adb.ensure_screen_awake()
        adb.start_main_activity(APP_TARGET.main_activity_component)
        results = [
            _run_one_nodejs_image(
                ctx,
                docker,
                image,
                pull=pull,
                https_url=https_url,
                env_vars=env_vars,
                timeout_sec=timeout_sec,
            )
            for image in target_images
        ]
    all_passed = all(item["passed"] for item in results)
    write_json(
        os.path.join(ctx.report, "summary.json"),
        {"all_passed": all_passed, "results": results},
    )
    if not all_passed:
        failed_imgs = [item["image"] for item in results if not item["passed"]]
        raise RuntimeError(
            f"nodejs-x64 verification failed for {', '.join(failed_imgs)}; see {ctx.report}"
        )

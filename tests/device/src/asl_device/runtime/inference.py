"""End-to-end KServe v2 / Triton inference device test runner."""

from __future__ import annotations

import concurrent.futures
import hashlib
import json
import os
import re
import sys
from typing import Any

from devtools_common.adb_core import AdbError, resolve_adb_bin

from ..core.bazel import bazel_build_outputs, first_target_output
from ..core.context import DeviceContext
from ..core.docker import DockerClient
from ..core.stats import file_digest, write_json
from ..core.workspace import DeviceWorkspace

INFERENCE_IMAGE_REPO = "rosetta-inference"
INFERENCE_IMAGE_TAG = "latest"
INFERENCE_IMAGE_REF = f"{INFERENCE_IMAGE_REPO}:{INFERENCE_IMAGE_TAG}"
INFERENCE_DIGEST_LABEL = "dev.asl.inference.digest"
_TARGET_ROOTFS_TAR = "//tests/inference:rootfs_tar"
_GUEST_PYTHON = "/usr/bin/python3"
_GUEST_SUITE = "/opt/test/guest_inference_suite.py"
_TOTAL_PSS_RE = re.compile(r"TOTAL PSS:\s+(\d+)")


def _container_key(docker_cid: str) -> str:
    return hashlib.sha256(f"moby:{docker_cid}".encode()).hexdigest()[:16]


def _parse_last_json(stdout: str, label: str) -> dict[str, Any]:
    for line in reversed(stdout.splitlines()):
        stripped = line.strip()
        if stripped.startswith("{") and stripped.endswith("}"):
            parsed = json.loads(stripped)
            if isinstance(parsed, dict):
                return parsed
    raise RuntimeError(f"{label}: expected JSON result in stdout, got:\n{stdout}")


def _find_inference_pid(ws: DeviceWorkspace) -> int | None:
    out = ws.adb.shell("ps", "-A", "-T", "-o", "PID,COMM")
    for line in out.splitlines():
        parts = line.split(None, 1)
        if len(parts) == 2 and parts[0].isdigit() and "asl-inference" in parts[1]:
            return int(parts[0])
    return None


def _sample_pid_resources(ws: DeviceWorkspace, pid: int) -> dict[str, int]:
    fd_out = ws.run_as("ls", "-1", f"/proc/{pid}/fd")
    fd_count = len([line for line in fd_out.splitlines() if line.strip()])
    mem_out = ws.adb.shell("dumpsys", "meminfo", str(pid))
    m = _TOTAL_PSS_RE.search(mem_out)
    pss_kib = int(m.group(1)) if m else -1
    return {"pid": pid, "fd_count": fd_count, "total_pss_kib": pss_kib}


def _run_as_exists(ws: DeviceWorkspace, path: str, *, is_file: bool = False) -> bool:
    try:
        ws.run_as("test", "-f" if is_file else "-e", path)
    except AdbError:
        return False
    return True


def _ensure_inference_image(ctx: DeviceContext, docker: DockerClient) -> str:
    outputs, _ = bazel_build_outputs(ctx, "", _TARGET_ROOTFS_TAR)
    tar_path = first_target_output(outputs, _TARGET_ROOTFS_TAR)
    digest = file_digest(tar_path)[:24]
    if docker.image_label(INFERENCE_IMAGE_REF, INFERENCE_DIGEST_LABEL) == digest:
        print(
            f"inference: reusing cached image {INFERENCE_IMAGE_REF} (digest={digest})",
            file=sys.stderr,
        )
        return digest
    print(
        f"inference: importing container image {INFERENCE_IMAGE_REF} (digest={digest})...",
        file=sys.stderr,
    )
    docker.import_image_file(
        INFERENCE_IMAGE_REPO,
        INFERENCE_IMAGE_TAG,
        tar_path,
        labels={INFERENCE_DIGEST_LABEL: digest},
        timeout=600.0,
    )
    return digest


def _run_isolation_pair(docker: DockerClient, rounds: int) -> dict[str, Any]:
    def _worker(tag: str, seed: int) -> dict[str, Any]:
        stdout, stderr, code = docker.run_container(
            INFERENCE_IMAGE_REF,
            [
                _GUEST_PYTHON,
                _GUEST_SUITE,
                "--mode",
                "isolation",
                "--tag",
                tag,
                "--seed",
                str(seed),
                "--rounds",
                str(rounds),
            ],
            labels={"dev.asl.inference": "true"},
            timeout=300.0,
        )
        if code != 0:
            raise RuntimeError(
                f"isolation container {tag} failed (rc={code}):\nstdout={stdout}\nstderr={stderr}"
            )
        return _parse_last_json(stdout, f"isolation-{tag}")

    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        fut_a = pool.submit(_worker, "A", 101)
        fut_b = pool.submit(_worker, "B", 202)
        res_a = fut_a.result()
        res_b = fut_b.result()
    return {"container_a": res_a, "container_b": res_b}


def _run_lifecycle_check(ws: DeviceWorkspace, docker: DockerClient) -> dict[str, Any]:
    cid = docker.create_container(
        INFERENCE_IMAGE_REF,
        ["/bin/sleep", "300"],
        labels={"dev.asl.inference": "true"},
    )
    key = _container_key(cid)
    sock_dir = f"run/inference/{key}"
    models_dir = f"run/inference/models/{key}"
    try:
        docker.start_container(cid)
        stdout, _ = docker.exec_container_stream(
            cid,
            [_GUEST_PYTHON, _GUEST_SUITE, "--mode", "persist-stage"],
            timeout=120.0,
            on_stderr_line=lambda line: print(f"[persist-stage] {line}", file=sys.stderr),
        )
        _parse_last_json(stdout, "persist-stage")

        docker.stop_container(cid)
        sock_exists = _run_as_exists(ws, sock_dir)
        model_exists = _run_as_exists(ws, f"{models_dir}/persist_model/1/model.onnx", is_file=True)
        if sock_exists or not model_exists:
            raise RuntimeError(
                f"after stop expected sock=False model=True for key={key}, "
                f"got sock={sock_exists} model={model_exists}"
            )

        docker.start_container(cid)
        out2, _ = docker.exec_container_stream(
            cid,
            [_GUEST_PYTHON, _GUEST_SUITE, "--mode", "persist-check"],
            timeout=120.0,
            on_stderr_line=lambda line: print(f"[persist-check] {line}", file=sys.stderr),
        )
        persist_res = _parse_last_json(out2, "persist-check")
    finally:
        docker.remove_container(cid)

    sock_after_rm = _run_as_exists(ws, sock_dir)
    models_after_rm = _run_as_exists(ws, models_dir)
    if sock_after_rm or models_after_rm:
        raise RuntimeError(
            f"after rm expected sock=False models=False for key={key}, "
            f"got sock={sock_after_rm} models={models_after_rm}"
        )
    return {
        "key": key,
        "after_stop": "sock=0,model=1",
        "after_rm": "sock=0,models=0",
        **persist_res,
    }


def _run_subcontainer_rejection_check(docker: DockerClient) -> dict[str, Any]:
    parent = docker.create_container(INFERENCE_IMAGE_REF, ["/bin/sleep", "120"])
    child = ""
    try:
        docker.start_container(parent)
        child = docker.create_container_with_config(
            {
                "Image": INFERENCE_IMAGE_REF,
                "Cmd": ["/bin/true"],
                "Labels": {"dev.asl.inference": "true"},
                "HostConfig": {"NetworkMode": f"container:{parent}"},
            }
        )
        try:
            docker.start_container(child)
        except RuntimeError as exc:
            msg = str(exc)
            lower = msg.lower()
            if "not implemented" not in lower and "not supported" not in lower:
                raise RuntimeError(
                    f"subcontainer failed with unexpected error (want ErrNotImplemented): {msg}"
                ) from exc
            return {"rejected": True, "error": msg}
        raise RuntimeError(
            "shared-network subcontainer with dev.asl.inference unexpectedly started"
        )
    finally:
        if child:
            docker.remove_container(child)
        docker.remove_container(parent)


def _run_missing_split_check(docker: DockerClient) -> dict[str, Any]:
    cid = docker.create_container(
        INFERENCE_IMAGE_REF,
        ["/bin/true"],
        labels={"dev.asl.inference": "true"},
    )
    try:
        try:
            docker.start_container(cid)
        except RuntimeError as exc:
            msg = str(exc)
            if "inference" not in msg.lower() and "not installed" not in msg.lower():
                raise RuntimeError(
                    f"missing-split start failed with unexpected error: {msg}"
                ) from exc
            return {"rejected": True, "error": msg}
        raise RuntimeError(
            "container with dev.asl.inference unexpectedly started without split_inference installed"
        )
    finally:
        docker.remove_container(cid)


def run_inference(
    ctx: DeviceContext,
    *,
    stress_rounds: int = 20,
    infers_per_round: int = 3,
    isolation_rounds: int = 10,
    expect_missing_split: bool = False,
) -> None:
    """Run the Phase 1 KServe v2 inference E2E suite on a connected Android device."""
    with (
        DeviceWorkspace.open(ctx) as ws,
        DockerClient.connect(ctx.serial, adb_bin=resolve_adb_bin()) as docker,
    ):
        ws.adb.ensure_screen_awake()
        ws.start_main_activity()
        image_digest = _ensure_inference_image(ctx, docker)

        if expect_missing_split:
            res = _run_missing_split_check(docker)
            summary: dict[str, Any] = {
                "image_digest": image_digest,
                "missing_split": res,
            }
            write_json(os.path.join(ctx.report, "summary.json"), summary)
            print(json.dumps(summary, indent=2, sort_keys=True))
            return

        # 1. Single-container full suite + steady-state stress loop with host FD/PSS sampling.
        cid = docker.create_container(
            INFERENCE_IMAGE_REF,
            ["/bin/sleep", "600"],
            labels={"dev.asl.inference": "true"},
        )
        try:
            docker.start_container(cid)
            stdout, _ = docker.exec_container_stream(
                cid,
                [_GUEST_PYTHON, _GUEST_SUITE, "--mode", "suite"],
                timeout=300.0,
                on_stderr_line=lambda line: print(f"[suite] {line}", file=sys.stderr),
            )
            suite_res = _parse_last_json(stdout, "suite")

            inf_pid = _find_inference_pid(ws)
            if inf_pid is None:
                raise RuntimeError("could not locate running InferenceService PID after suite run")
            res_before = _sample_pid_resources(ws, inf_pid)

            stress_out, _ = docker.exec_container_stream(
                cid,
                [
                    _GUEST_PYTHON,
                    _GUEST_SUITE,
                    "--mode",
                    "stress",
                    "--stress-rounds",
                    str(stress_rounds),
                    "--infers-per-round",
                    str(infers_per_round),
                ],
                timeout=600.0,
                on_stderr_line=lambda line: print(f"[stress] {line}", file=sys.stderr),
            )
            stress_res = _parse_last_json(stress_out, "stress")
            res_after = _sample_pid_resources(ws, inf_pid)
        finally:
            docker.remove_container(cid)

        # 2. Dual-container A/B concurrent isolation.
        iso_res = _run_isolation_pair(docker, isolation_rounds)

        # 3. Stop / start model persistence and rm cleanup.
        lifecycle_res = _run_lifecycle_check(ws, docker)

        # 4. Shared-network subcontainer rejection.
        subcontainer_res = _run_subcontainer_rejection_check(docker)

        # 5. Plain container unaffected.
        plain_out, plain_err, plain_rc = docker.run_container(
            INFERENCE_IMAGE_REF,
            [_GUEST_PYTHON, _GUEST_SUITE, "--mode", "plain-check"],
            timeout=120.0,
        )
        if plain_rc != 0:
            raise RuntimeError(
                f"plain container check failed (rc={plain_rc}):\n{plain_out}\n{plain_err}"
            )
        plain_res = _parse_last_json(plain_out, "plain-check")

        fd_delta = (
            res_after["fd_count"] - res_before["fd_count"]
            if res_before.get("fd_count", -1) >= 0 and res_after.get("fd_count", -1) >= 0
            else None
        )
        summary = {
            "image_digest": image_digest,
            "suite": suite_res,
            "stress": {
                **stress_res,
                "resources_before": res_before,
                "resources_after": res_after,
                "fd_delta": fd_delta,
            },
            "isolation": iso_res,
            "lifecycle": lifecycle_res,
            "subcontainer": subcontainer_res,
            "plain_container": plain_res,
        }
        write_json(os.path.join(ctx.report, "summary.json"), summary)
        print(json.dumps(summary, indent=2, sort_keys=True))
        if fd_delta is not None and fd_delta > 2:
            raise RuntimeError(
                f"InferenceService FD leak detected across {stress_rounds} rounds: "
                f"before={res_before['fd_count']} after={res_after['fd_count']}"
            )

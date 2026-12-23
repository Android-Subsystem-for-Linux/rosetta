#!/usr/bin/env python3
"""Guest-side KServe v2 / Triton inference E2E test suite using stock tritonclient[grpc]."""

from __future__ import annotations

import argparse
import contextlib
import json
import multiprocessing as mp
import os
import shutil
import sys
import time
from pathlib import Path
from typing import Any

import numpy as np
import tritonclient.grpc as grpcclient
import tritonclient.utils.shared_memory as shm
from guest_helpers import DEFAULT_SOCKET_URL, INFERENCE_DOCS_ROOT, MODELS_ROOT, OPT_MODELS
from guest_helpers import check_inference_docs as _check_inference_docs
from guest_helpers import check_sealed_ftruncate_eperm as _check_sealed_ftruncate_eperm
from guest_helpers import check_stream_infer as _check_stream_infer
from guest_helpers import infer_raw as _infer_raw
from guest_helpers import infer_shm as _infer_shm
from guest_helpers import make_input_array as _make_input_array
from guest_helpers import max_abs_diff as _max_abs_diff
from guest_helpers import shm_pair as _shm_pair
from guest_helpers import stage_model as _stage_model
from tritonclient.utils import InferenceServerException


def _check_shm_roundtrip(
    client: grpcclient.InferenceServerClient,
    model_name: str,
    in_m: dict[str, Any],
    out_m: dict[str, Any],
    arr1: Any,
    raw_out1: Any,
    arr2: Any,
    raw_out2: Any,
) -> dict[str, Any]:
    out_shape = [int(d) if int(d) > 0 else 1 for d in out_m["shape"]]
    in_bytes, out_bytes = int(arr1.nbytes), int(raw_out1.nbytes)

    # Order 1: register-before-write using portable POSIX key with leading '/'.
    with _shm_pair(client, "in_r", "/mb_in", in_bytes, "out_r", "/mb_out", out_bytes) as (
        in_h,
        out_h,
    ):
        status = client.get_system_shared_memory_status(region_name="in_r", as_json=True)
        if "in_r" not in status.get("regions", {}):
            raise AssertionError(f"registered shm region missing in status: {status}")

        shm.set_shared_memory_region(in_h, [arr1])
        shm_out1, rbw_ms = _infer_shm(
            client,
            model_name,
            in_m["name"],
            in_m["datatype"],
            list(arr1.shape),
            "in_r",
            in_bytes,
            out_m["name"],
            out_m["datatype"],
            out_shape,
            "out_r",
            out_bytes,
            out_h,
        )
        diff1 = _max_abs_diff(shm_out1, raw_out1)
        if diff1 > 1e-5:
            raise AssertionError(f"register-before-write shm vs raw diff={diff1} > 1e-5")

        # Overwrite the same already-registered shm in-place to prove zero-copy live pages.
        shm.set_shared_memory_region(in_h, [arr2])
        shm_out2, _ = _infer_shm(
            client,
            model_name,
            in_m["name"],
            in_m["datatype"],
            list(arr2.shape),
            "in_r",
            in_bytes,
            out_m["name"],
            out_m["datatype"],
            out_shape,
            "out_r",
            out_bytes,
            out_h,
        )
        diff2 = _max_abs_diff(shm_out2, raw_out2)
        if diff2 > 1e-5:
            raise AssertionError(f"in-place reuse shm vs raw diff={diff2} > 1e-5")
        if _max_abs_diff(shm_out1, shm_out2) == 0.0:
            raise AssertionError("distinct inputs produced identical outputs")

        _check_sealed_ftruncate_eperm("/dev/shm/mb_in")
        # Confirm server remains healthy immediately after blocked ftruncate(0).
        _infer_shm(
            client,
            model_name,
            in_m["name"],
            in_m["datatype"],
            list(arr2.shape),
            "in_r",
            in_bytes,
            out_m["name"],
            out_m["datatype"],
            out_shape,
            "out_r",
            out_bytes,
            out_h,
        )

    # Order 2: write-before-register.
    with _shm_pair(
        client,
        "in_wb",
        "/mb_in_wb",
        in_bytes,
        "out_wb",
        "/mb_out_wb",
        out_bytes,
        initial_input=arr1,
    ) as (_, out_wb):
        shm_wb, wbr_ms = _infer_shm(
            client,
            model_name,
            in_m["name"],
            in_m["datatype"],
            list(arr1.shape),
            "in_wb",
            in_bytes,
            out_m["name"],
            out_m["datatype"],
            out_shape,
            "out_wb",
            out_bytes,
            out_wb,
        )
        diff_wb = _max_abs_diff(shm_wb, raw_out1)
        if diff_wb > 1e-5:
            raise AssertionError(f"write-before-register shm vs raw diff={diff_wb} > 1e-5")

    return {
        "register_before_write_ms": round(rbw_ms, 3),
        "write_before_register_ms": round(wbr_ms, 3),
        "max_diff_rbw": diff1,
        "max_diff_reuse": diff2,
        "max_diff_wbr": diff_wb,
        "ftruncate_sealed_eperm": True,
    }


def _expect_invalid_argument(fn: Any, desc: str) -> None:
    try:
        fn()
    except InferenceServerException as exc:
        status = (exc.status() or "").upper()
        msg = str(exc).upper()
        if "INVALID_ARGUMENT" not in status and "INVALID" not in msg:
            raise AssertionError(
                f"{desc} raised unexpected status={exc.status()!r} msg={exc}"
            ) from exc
        return
    raise AssertionError(f"{desc} unexpectedly succeeded")


def _check_security(
    client: grpcclient.InferenceServerClient,
    model_name: str,
    model_path: Path,
    in_m: dict[str, Any],
    out_name: str,
    arr: Any,
    baseline_out: Any,
) -> dict[str, bool]:
    # 1. /dev/shm traversal, zero-size, and symlink escapes rejected.
    _expect_invalid_argument(
        lambda: client.register_system_shared_memory("bad_rel", "../passwd", 4096),
        "shm traversal '../passwd'",
    )
    _expect_invalid_argument(
        lambda: client.register_system_shared_memory("bad_sub", "a/b", 4096),
        "shm nested 'a/b'",
    )
    _expect_invalid_argument(
        lambda: client.register_system_shared_memory("bad_zero", "/zero_key", 0),
        "shm byte_size == 0",
    )

    sym_shm = Path("/dev/shm/sym_escape")
    sym_shm.unlink(missing_ok=True)
    sym_shm.symlink_to("/etc/passwd")
    try:
        _expect_invalid_argument(
            lambda: client.register_system_shared_memory("bad_sym", "sym_escape", 4096),
            "shm symlink 'sym_escape'",
        )
    finally:
        sym_shm.unlink(missing_ok=True)

    # 2. Model repository traversal and symlink escape rejected.
    _expect_invalid_argument(
        lambda: client.load_model("../escape"),
        "model repo traversal '../escape'",
    )
    sym_model_dir = MODELS_ROOT / "sym_escape_model" / "1"
    sym_model_dir.mkdir(parents=True, exist_ok=True)
    sym_model = sym_model_dir / "model.onnx"
    sym_model.unlink(missing_ok=True)
    sym_model.symlink_to("/etc/passwd")
    try:
        _expect_invalid_argument(
            lambda: client.load_model("sym_escape_model"),
            "model repo symlink escape",
        )
    finally:
        shutil.rmtree(MODELS_ROOT / "sym_escape_model", ignore_errors=True)

    # 3. Truncating a loaded model file on disk must not crash or corrupt the loaded session.
    os.truncate(model_path, 0)
    after_trunc, _ = _infer_raw(client, model_name, in_m["name"], in_m["datatype"], out_name, arr)
    if _max_abs_diff(after_trunc, baseline_out) > 1e-5:
        raise AssertionError("loaded model affected by post-load truncate(0)")
    shutil.copyfile(OPT_MODELS / "mobilenetv2-12.onnx", model_path)

    return {
        "shm_traversal_rejected": True,
        "shm_symlink_rejected": True,
        "shm_zero_size_rejected": True,
        "repo_traversal_rejected": True,
        "repo_symlink_rejected": True,
        "model_truncate_isolated": True,
    }


def _mp_worker(shm_name: str, q: Any) -> None:
    attached = mp.shared_memory.SharedMemory(name=shm_name)
    try:
        payload = bytes(attached.buf[:16])
        attached.buf[:16] = payload[::-1]
        q.put("ok")
    finally:
        attached.close()


def _check_native_tmpfs_multiprocessing() -> bool:
    seg = mp.shared_memory.SharedMemory(create=True, size=64)
    try:
        seg.buf[:16] = b"0123456789ABCDEF"
        ctx = mp.get_context("fork")
        q: Any = ctx.Queue()
        proc = ctx.Process(target=_mp_worker, args=(seg.name, q))
        proc.start()
        proc.join(timeout=15)
        if proc.exitcode != 0:
            raise AssertionError(f"multiprocessing worker exited with {proc.exitcode}")
        if q.get(timeout=5) != "ok" or bytes(seg.buf[:16]) != b"FEDCBA9876543210":
            raise AssertionError("multiprocessing /dev/shm roundtrip mismatch")
    finally:
        seg.close()
        seg.unlink()
    return True


def _run_suite(url: str) -> dict[str, Any]:
    docs_ok = _check_inference_docs()
    client = grpcclient.InferenceServerClient(url=url)
    try:
        assert client.is_server_live(), "ServerLive returned False"
        assert client.is_server_ready(), "ServerReady returned False"
        srv_meta = client.get_server_metadata(as_json=True)
        assert srv_meta.get("name") == "asl-inference", f"unexpected server metadata: {srv_meta}"

        fp32_path = _stage_model("mobilenetv2_fp32", "mobilenetv2-12.onnx")
        _stage_model("mobilenetv2_int8", "mobilenetv2-12-int8.onnx")

        indexed = {
            m["name"] for m in client.get_model_repository_index(as_json=True).get("models", [])
        }
        assert {"mobilenetv2_fp32", "mobilenetv2_int8"}.issubset(indexed)

        client.load_model("mobilenetv2_fp32")
        assert client.is_model_ready("mobilenetv2_fp32")
        fp32_meta = client.get_model_metadata("mobilenetv2_fp32", as_json=True)
        fp32_cfg = client.get_model_config("mobilenetv2_fp32", as_json=True)
        assert fp32_cfg.get("config", {}).get("name") == "mobilenetv2_fp32"
        in_m, out_m = fp32_meta["inputs"][0], fp32_meta["outputs"][0]

        arr1 = _make_input_array(in_m["shape"], in_m["datatype"], seed=42)
        arr2 = _make_input_array(in_m["shape"], in_m["datatype"], seed=99)
        raw_out1, raw_ms1 = _infer_raw(
            client, "mobilenetv2_fp32", in_m["name"], in_m["datatype"], out_m["name"], arr1
        )
        raw_out2, _ = _infer_raw(
            client, "mobilenetv2_fp32", in_m["name"], in_m["datatype"], out_m["name"], arr2
        )
        assert np.all(np.isfinite(raw_out1)), "FP32 output contains non-finite values"
        fp32_top1 = int(np.argmax(raw_out1))

        shm_stats = _check_shm_roundtrip(
            client, "mobilenetv2_fp32", in_m, out_m, arr1, raw_out1, arr2, raw_out2
        )
        stream_stats = _check_stream_infer(
            client, "mobilenetv2_fp32", in_m, out_m["name"], arr1, raw_out1, arr2, raw_out2
        )
        sec_stats = _check_security(
            client, "mobilenetv2_fp32", fp32_path, in_m, out_m["name"], arr1, raw_out1
        )

        # Explicit KIND_CPU reference model via config.pbtxt.
        _stage_model(
            "mobilenetv2_cpu",
            "mobilenetv2-12.onnx",
            config_pbtxt=(
                'name: "mobilenetv2_cpu"\n'
                'platform: "onnxruntime_onnx"\n'
                "instance_group [{ count: 1 kind: KIND_CPU }]\n"
            ),
        )
        client.load_model("mobilenetv2_cpu")
        cpu_out1, cpu_ms1 = _infer_raw(
            client, "mobilenetv2_cpu", in_m["name"], in_m["datatype"], out_m["name"], arr1
        )
        cpu_top1 = int(np.argmax(cpu_out1))
        default_vs_cpu_diff = _max_abs_diff(raw_out1, cpu_out1)
        assert fp32_top1 == cpu_top1, f"default top1 {fp32_top1} != cpu top1 {cpu_top1}"
        assert default_vs_cpu_diff <= 1e-2, f"default vs cpu diff {default_vs_cpu_diff} > 1e-2"
        client.unload_model("mobilenetv2_cpu")

        # INT8 model (raw + shm).
        client.load_model("mobilenetv2_int8")
        int8_meta = client.get_model_metadata("mobilenetv2_int8", as_json=True)
        i8_in, i8_out = int8_meta["inputs"][0], int8_meta["outputs"][0]
        i8_arr = _make_input_array(i8_in["shape"], i8_in["datatype"], seed=42)
        int8_raw, int8_ms = _infer_raw(
            client, "mobilenetv2_int8", i8_in["name"], i8_in["datatype"], i8_out["name"], i8_arr
        )
        assert np.all(np.isfinite(int8_raw)), "INT8 output contains non-finite values"
        with _shm_pair(
            client,
            "i8_in",
            "/mb_i8_in",
            int(i8_arr.nbytes),
            "i8_out",
            "/mb_i8_out",
            int(int8_raw.nbytes),
            initial_input=i8_arr,
        ) as (_, i8_out_h):
            int8_shm, _ = _infer_shm(
                client,
                "mobilenetv2_int8",
                i8_in["name"],
                i8_in["datatype"],
                list(i8_arr.shape),
                "i8_in",
                int(i8_arr.nbytes),
                i8_out["name"],
                i8_out["datatype"],
                list(int8_raw.shape),
                "i8_out",
                int(int8_raw.nbytes),
                i8_out_h,
            )
            int8_shm_diff = _max_abs_diff(int8_shm, int8_raw)
            assert int8_shm_diff <= 1e-5, f"INT8 shm vs raw diff={int8_shm_diff}"

        client.unload_model("mobilenetv2_int8")
        client.unload_model("mobilenetv2_fp32")
        mp_ok = _check_native_tmpfs_multiprocessing()

        return {
            "mode": "suite",
            "docs_mounted": docs_ok,
            "server": srv_meta,
            "fp32": {
                "input": in_m,
                "output": out_m,
                "raw_ms": round(raw_ms1, 3),
                "cpu_ms": round(cpu_ms1, 3),
                "top1": fp32_top1,
                "cpu_top1": cpu_top1,
                "default_vs_cpu_max_diff": default_vs_cpu_diff,
            },
            "int8": {
                "raw_ms": round(int8_ms, 3),
                "top1": int(np.argmax(int8_raw)),
                "shm_vs_raw_max_diff": int8_shm_diff,
            },
            "shm": shm_stats,
            "stream": stream_stats,
            "security": sec_stats,
            "native_tmpfs_multiprocessing": mp_ok,
        }
    finally:
        client.close()


def _run_stress(url: str, stress_rounds: int, infers_per_round: int) -> dict[str, Any]:
    _stage_model("stress_model", "mobilenetv2-12-int8.onnx")
    client = grpcclient.InferenceServerClient(url=url)
    try:
        client.load_model("stress_model")
        meta = client.get_model_metadata("stress_model", as_json=True)
        in_m, out_m = meta["inputs"][0], meta["outputs"][0]
        arr = _make_input_array(in_m["shape"], in_m["datatype"], seed=13)
        raw, _ = _infer_raw(
            client, "stress_model", in_m["name"], in_m["datatype"], out_m["name"], arr
        )
        client.unload_model("stress_model")

        t0 = time.monotonic()
        for _ in range(stress_rounds):
            client.load_model("stress_model")
            try:
                with _shm_pair(
                    client,
                    "st_in",
                    "/st_in",
                    int(arr.nbytes),
                    "st_out",
                    "/st_out",
                    int(raw.nbytes),
                    initial_input=arr,
                ) as (_, out_h):
                    for _ in range(infers_per_round):
                        _infer_shm(
                            client,
                            "stress_model",
                            in_m["name"],
                            in_m["datatype"],
                            list(arr.shape),
                            "st_in",
                            int(arr.nbytes),
                            out_m["name"],
                            out_m["datatype"],
                            list(raw.shape),
                            "st_out",
                            int(raw.nbytes),
                            out_h,
                        )
            finally:
                with contextlib.suppress(InferenceServerException):
                    client.unload_model("stress_model")
        return {
            "mode": "stress",
            "stress_rounds": stress_rounds,
            "infers_per_round": infers_per_round,
            "elapsed_s": round(time.monotonic() - t0, 3),
        }
    finally:
        client.close()


def _run_isolation(url: str, tag: str, seed: int, rounds: int) -> dict[str, Any]:
    onnx_file = "mobilenetv2-12.onnx" if tag == "A" else "mobilenetv2-12-int8.onnx"
    _stage_model("shared_model", onnx_file)
    client = grpcclient.InferenceServerClient(url=url)
    try:
        client.load_model("shared_model")
        meta = client.get_model_metadata("shared_model", as_json=True)
        in_m, out_m = meta["inputs"][0], meta["outputs"][0]
        arr = _make_input_array(in_m["shape"], in_m["datatype"], seed=seed)
        baseline, _ = _infer_raw(
            client, "shared_model", in_m["name"], in_m["datatype"], out_m["name"], arr
        )
        max_diff = 0.0
        with _shm_pair(
            client,
            "same_in",
            "/same_key_in",
            int(arr.nbytes),
            "same_out",
            "/same_key_out",
            int(baseline.nbytes),
            initial_input=arr,
        ) as (_, out_h):
            for _ in range(rounds):
                got, _ = _infer_shm(
                    client,
                    "shared_model",
                    in_m["name"],
                    in_m["datatype"],
                    list(arr.shape),
                    "same_in",
                    int(arr.nbytes),
                    out_m["name"],
                    out_m["datatype"],
                    list(baseline.shape),
                    "same_out",
                    int(baseline.nbytes),
                    out_h,
                )
                diff = _max_abs_diff(got, baseline)
                if diff > 1e-5:
                    raise AssertionError(f"container {tag} crosstalk detected: diff={diff}")
                max_diff = max(max_diff, diff)
        client.unload_model("shared_model")
        return {
            "mode": "isolation",
            "tag": tag,
            "rounds": rounds,
            "top1": int(np.argmax(baseline)),
            "max_diff": max_diff,
        }
    finally:
        client.close()


def _run_persist_stage(url: str) -> dict[str, Any]:
    _stage_model("persist_model", "mobilenetv2-12-int8.onnx")
    client = grpcclient.InferenceServerClient(url=url)
    try:
        client.load_model("persist_model")
        assert client.is_model_ready("persist_model")
        client.unload_model("persist_model")
        return {"mode": "persist-stage", "staged": True}
    finally:
        client.close()


def _run_persist_check(url: str) -> dict[str, Any]:
    model_file = MODELS_ROOT / "persist_model" / "1" / "model.onnx"
    if not model_file.is_file() or model_file.stat().st_size == 0:
        raise AssertionError(f"persisted model missing after stop/start: {model_file}")
    client = grpcclient.InferenceServerClient(url=url)
    try:
        client.load_model("persist_model")
        assert client.is_model_ready("persist_model")
        meta = client.get_model_metadata("persist_model", as_json=True)
        in_m, out_m = meta["inputs"][0], meta["outputs"][0]
        arr = _make_input_array(in_m["shape"], in_m["datatype"], seed=7)
        out, _ = _infer_raw(
            client, "persist_model", in_m["name"], in_m["datatype"], out_m["name"], arr
        )
        assert np.all(np.isfinite(out))
        client.unload_model("persist_model")
        return {"mode": "persist-check", "persisted": True, "top1": int(np.argmax(out))}
    finally:
        client.close()


def _run_plain_check() -> dict[str, Any]:
    if INFERENCE_DOCS_ROOT.exists():
        raise AssertionError(
            f"{INFERENCE_DOCS_ROOT} unexpectedly present without dev.asl.inference"
        )
    if Path("/mnt/asl/run/inference").exists():
        raise AssertionError(
            "/mnt/asl/run/inference unexpectedly present without dev.asl.inference"
        )
    if Path("/mnt/inference/models").exists():
        raise AssertionError("/mnt/inference/models unexpectedly present without dev.asl.inference")
    return {
        "mode": "plain-check",
        "native_tmpfs_multiprocessing": _check_native_tmpfs_multiprocessing(),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode",
        choices=("suite", "stress", "isolation", "persist-stage", "persist-check", "plain-check"),
        required=True,
    )
    parser.add_argument("--url", default=DEFAULT_SOCKET_URL)
    parser.add_argument("--stress-rounds", type=int, default=20)
    parser.add_argument("--infers-per-round", type=int, default=3)
    parser.add_argument("--tag", default="A")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--rounds", type=int, default=15)
    args = parser.parse_args()

    if args.mode == "suite":
        result = _run_suite(args.url)
    elif args.mode == "stress":
        result = _run_stress(args.url, args.stress_rounds, args.infers_per_round)
    elif args.mode == "isolation":
        result = _run_isolation(args.url, args.tag, args.seed, args.rounds)
    elif args.mode == "persist-stage":
        result = _run_persist_stage(args.url)
    elif args.mode == "persist-check":
        result = _run_persist_check(args.url)
    else:
        result = _run_plain_check()

    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        raise

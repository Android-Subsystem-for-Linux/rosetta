"""Shared Triton gRPC & POSIX `/dev/shm` helpers for guest inference tests."""

from __future__ import annotations

import contextlib
import errno
import os
import shutil
import time
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import numpy as np
import tritonclient.grpc as grpcclient
import tritonclient.utils.shared_memory as shm
from tritonclient.utils import InferenceServerException

DEFAULT_SOCKET_URL = "unix:///mnt/asl/run/inference/grpc.sock"
MODELS_ROOT = Path("/mnt/inference/models")
OPT_MODELS = Path("/opt/models")


def stage_model(name: str, onnx_filename: str, config_pbtxt: str | None = None) -> Path:
    model_dir = MODELS_ROOT / name
    ver_dir = model_dir / "1"
    ver_dir.mkdir(parents=True, exist_ok=True)
    dst = ver_dir / "model.onnx"
    shutil.copyfile(OPT_MODELS / onnx_filename, dst)
    cfg = model_dir / "config.pbtxt"
    if config_pbtxt is not None:
        cfg.write_text(config_pbtxt, encoding="utf-8")
    elif cfg.exists():
        cfg.unlink()
    return dst


def np_dtype_from_triton(dtype: str) -> Any:
    mapping = {
        "FP32": np.float32,
        "FP16": np.float16,
        "FP64": np.float64,
        "INT8": np.int8,
        "INT16": np.int16,
        "INT32": np.int32,
        "INT64": np.int64,
        "UINT8": np.uint8,
        "UINT16": np.uint16,
        "UINT32": np.uint32,
        "UINT64": np.uint64,
        "BOOL": np.bool_,
    }
    if dtype not in mapping:
        raise AssertionError(f"unexpected Triton datatype {dtype!r}")
    return mapping[dtype]


def make_input_array(shape: list[int | str], dtype: str, seed: int) -> Any:
    concrete = [int(dim) if int(dim) > 0 else 1 for dim in shape]
    rng = np.random.default_rng(seed)
    np_dt = np_dtype_from_triton(dtype)
    if np.issubdtype(np_dt, np.floating):
        return rng.uniform(-1.0, 1.0, size=concrete).astype(np_dt)
    if np_dt == np.uint8:
        return rng.integers(0, 255, size=concrete, dtype=np.uint8)
    if np_dt == np.int8:
        return rng.integers(-128, 127, size=concrete, dtype=np.int8)
    return rng.integers(0, 16, size=concrete, dtype=np_dt)


def max_abs_diff(a: Any, b: Any) -> float:
    return float(np.max(np.abs(a.astype(np.float64) - b.astype(np.float64))))


def infer_raw(
    client: grpcclient.InferenceServerClient,
    model_name: str,
    in_name: str,
    in_dtype: str,
    out_name: str,
    arr: Any,
) -> tuple[Any, float]:
    inp = grpcclient.InferInput(in_name, list(arr.shape), in_dtype)
    inp.set_data_from_numpy(arr)
    req_out = grpcclient.InferRequestedOutput(out_name)
    t0 = time.monotonic()
    res = client.infer(model_name, inputs=[inp], outputs=[req_out])
    elapsed_ms = (time.monotonic() - t0) * 1000.0
    out = res.as_numpy(out_name)
    if out is None:
        raise AssertionError(f"raw infer returned None for output {out_name!r}")
    return out, elapsed_ms


@contextlib.contextmanager
def shm_pair(
    client: grpcclient.InferenceServerClient,
    in_reg: str,
    in_key: str,
    in_bytes: int,
    out_reg: str,
    out_key: str,
    out_bytes: int,
    *,
    initial_input: Any | None = None,
) -> Iterator[tuple[Any, Any]]:
    """Create, register, and deterministically clean up an input/output `/dev/shm` pair."""
    in_h = shm.create_shared_memory_region(in_reg, in_key, in_bytes, create_only=True)
    out_h = shm.create_shared_memory_region(out_reg, out_key, out_bytes, create_only=True)
    try:
        if initial_input is not None:
            shm.set_shared_memory_region(in_h, [initial_input])
        client.register_system_shared_memory(in_reg, in_key, in_bytes)
        client.register_system_shared_memory(out_reg, out_key, out_bytes)
        yield in_h, out_h
    finally:
        with contextlib.suppress(InferenceServerException):
            client.unregister_system_shared_memory(in_reg)
        with contextlib.suppress(InferenceServerException):
            client.unregister_system_shared_memory(out_reg)
        with contextlib.suppress(Exception):
            shm.destroy_shared_memory_region(in_h)
        with contextlib.suppress(Exception):
            shm.destroy_shared_memory_region(out_h)


def infer_shm(
    client: grpcclient.InferenceServerClient,
    model_name: str,
    in_name: str,
    in_dtype: str,
    in_shape: list[int],
    in_reg: str,
    in_bytes: int,
    out_name: str,
    out_dtype: str,
    out_shape: list[int],
    out_reg: str,
    out_bytes: int,
    out_handle: Any,
) -> tuple[Any, float]:
    inp = grpcclient.InferInput(in_name, in_shape, in_dtype)
    inp.set_shared_memory(in_reg, in_bytes)
    req_out = grpcclient.InferRequestedOutput(out_name)
    req_out.set_shared_memory(out_reg, out_bytes)
    t0 = time.monotonic()
    client.infer(model_name, inputs=[inp], outputs=[req_out])
    elapsed_ms = (time.monotonic() - t0) * 1000.0
    out_np_dtype = np_dtype_from_triton(out_dtype)
    got = shm.get_contents_as_numpy(out_handle, out_np_dtype, out_shape).copy()
    return got, elapsed_ms


def check_sealed_ftruncate_eperm(shm_path: str) -> None:
    fd = os.open(shm_path, os.O_RDWR)
    try:
        try:
            os.ftruncate(fd, 0)
        except OSError as exc:
            if exc.errno != errno.EPERM:
                raise AssertionError(
                    f"ftruncate(0) on {shm_path} returned errno={exc.errno}, want EPERM"
                ) from exc
        else:
            raise AssertionError(f"ftruncate(0) on {shm_path} unexpectedly succeeded")
    finally:
        os.close(fd)

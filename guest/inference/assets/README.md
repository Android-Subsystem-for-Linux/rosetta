# ASL Host-Accelerated Inference (KServe v2 / NVIDIA Triton gRPC)

This container has ASL host-accelerated ONNX inference enabled (`dev.asl.inference=true`).
You do **not** need custom drivers, patched runtimes, or host SDKs inside the container: connect with stock **`tritonclient[grpc]`** (Python / C++ / Go / Java) or any standard KServe v2 gRPC client.

## Container Paths & Endpoint

| Purpose | Path | Access | Notes |
| --- | --- | --- | --- |
| KServe v2 gRPC endpoint | `unix:///mnt/asl/run/inference/grpc.sock` | `ro` dir, `0666` socket | Isolated per container; gRPC only (no HTTP/REST socket) |
| Model repository | `/mnt/inference/models/` | `rw` | Isolated per container; persists across `stop`/`start`, deleted on `rm` |
| Zero-copy shared memory | `/dev/shm/<key>` | `rw` (`tmpfs`) | Standard POSIX `shm_open`; the host maps the same physical pages without copying |
| Context guide | `/mnt/asl/opt/inference/README.md` | `ro` (EROFS) | Usage guide & protocol reference |

## Model Repository Layout

Place ONNX models under `/mnt/inference/models/` using the standard Triton directory layout:

```text
/mnt/inference/models/
└── <model_name>/
    ├── config.pbtxt          # Optional (auto-inferred from ONNX metadata when omitted)
    └── <version>/            # Positive integer directory (e.g. 1, 2); highest is loaded
        ├── model.onnx
        └── model.onnx_data   # Optional sibling external weights
```

Rules:
- `<model_name>` must be a single path segment (no `/`, `\`, `.`, `..`, or NUL).
- Symlinks escaping the repository are rejected (`O_NOFOLLOW`).
- During `RepositoryModelLoad`, the host copies the model (and any sibling external weights) into host-private memory or staging storage before closing the container's file descriptor. Modifying or deleting files afterward does not affect an active session; call `load_model` again for a safe hot reload (in-flight requests finish on the previous session).

## Quickstart (Python `tritonclient[grpc]`)

Install stock packages inside the container:

```sh
pip install "tritonclient[grpc]" numpy
```

### 1. Load & Unary Inference (Raw Binary Tensors)

```python
import numpy as np
import tritonclient.grpc as grpcclient

client = grpcclient.InferenceServerClient(url="unix:///mnt/asl/run/inference/grpc.sock")
assert client.is_server_live() and client.is_server_ready()

client.load_model("my_model")  # reads /mnt/inference/models/my_model/<max_ver>/model.onnx
meta = client.get_model_metadata("my_model", as_json=True)
in_meta, out_meta = meta["inputs"][0], meta["outputs"][0]

shape = [int(d) if int(d) > 0 else 1 for d in in_meta["shape"]]
x = np.zeros(shape, dtype=np.float32)

inp = grpcclient.InferInput(in_meta["name"], list(x.shape), in_meta["datatype"])
inp.set_data_from_numpy(x)  # sends raw_input_contents (binary little-endian)
req_out = grpcclient.InferRequestedOutput(out_meta["name"])

res = client.infer("my_model", inputs=[inp], outputs=[req_out])
y = res.as_numpy(out_meta["name"])

client.unload_model("my_model")  # release host accelerator session when done
client.close()
```

### 2. Zero-Copy Inference via `/dev/shm`

Use POSIX System Shared Memory for large tensors (or when reusing buffers across frames).
Registering **before** writing avoids an initial page copy on first export.

```python
import numpy as np
import tritonclient.grpc as grpcclient
import tritonclient.utils.shared_memory as shm

client = grpcclient.InferenceServerClient(url="unix:///mnt/asl/run/inference/grpc.sock")
client.load_model("my_model")

x = np.zeros((1, 3, 224, 224), dtype=np.float32)
out_shape = [1, 1000]
in_bytes = x.nbytes
out_bytes = int(np.prod(out_shape)) * np.dtype(np.float32).itemsize

in_h = shm.create_shared_memory_region("in_reg", "/my_in", in_bytes, create_only=True)
out_h = shm.create_shared_memory_region("out_reg", "/my_out", out_bytes, create_only=True)
try:
    # Keys accept an optional single leading '/' (single segment under /dev/shm, no symlinks).
    client.register_system_shared_memory("in_reg", "/my_in", in_bytes)
    client.register_system_shared_memory("out_reg", "/my_out", out_bytes)

    shm.set_shared_memory_region(in_h, [x])  # live zero-copy write into shared pages

    inp = grpcclient.InferInput("input", list(x.shape), "FP32")
    inp.set_shared_memory("in_reg", in_bytes)
    out = grpcclient.InferRequestedOutput("output")
    out.set_shared_memory("out_reg", out_bytes)

    client.infer("my_model", inputs=[inp], outputs=[out])
    y = shm.get_contents_as_numpy(out_h, np.float32, out_shape).copy()
finally:
    client.unregister_system_shared_memory("in_reg")
    client.unregister_system_shared_memory("out_reg")
    shm.destroy_shared_memory_region(in_h)
    shm.destroy_shared_memory_region(out_h)
```

Shared memory caveats:
- Once a region is registered, the host seals `/dev/shm/<key>` with `F_SEAL_SHRINK` to protect against `SIGBUS`; calling `ftruncate` to shrink it returns `EPERM`.
- `byte_size` must be `> 0`, and output spans must not overlap any input or other output span on the same backing `/dev/shm/<key>` (even across aliased region names).

### 3. Bidirectional Streaming (`ModelStreamInfer`)

```python
import queue
import tritonclient.grpc as grpcclient

q: queue.Queue = queue.Queue()
client.start_stream(callback=lambda result, error: q.put((result, error)))
try:
    client.async_stream_infer("my_model", inputs=[inp], outputs=[req_out], request_id="f1")
    result, error = q.get(timeout=30.0)
finally:
    client.stop_stream()
```

Frames execute in FIFO order on the stream. Per-frame errors are returned in `ModelStreamInferResponse.error_message` (and delivered to `callback(None, InferenceServerException)`) without terminating the stream.

## Host Backends & Selection

Host inference runs on ONNX Runtime (`libonnxruntime.so`) and selects the execution backend in the following priority order:

1. Explicit `RepositoryModelLoadRequest.parameters["backend"]` (or `"provider"`), if passed.
2. `config.pbtxt` `parameters { key: "backend" value: { string_value: "<value>" } }`.
3. `config.pbtxt` with all `instance_group` entries set to `KIND_CPU` -> forces `cpu`.
4. Default **`auto`**: highest-priority installed and hardware-verified vendor NPU EP (`qnn` for Qualcomm Hexagon HTP, `neuropilot` for MediaTek NeuroPilot) -> Android `nnapi` -> `cpu` (XNNPACK).

Valid `backend` values: `auto`, `qnn`, `neuropilot`, `nnapi`, `cpu` (or `xnnpack`).

Example `config.pbtxt` forcing CPU reference execution:

```protobuf
name: "my_model"
platform: "onnxruntime_onnx"
instance_group [{ count: 1 kind: KIND_CPU }]
```

Additional keys in `RepositoryModelLoadRequest.parameters` are forwarded as execution provider (EP) options. For example, on MediaTek NeuroPilot, passing `NEURON_FLAG_USE_FP16="1"` allows FP32 models to run in FP16 on the NPU (the default `0` runs INT8/UINT8/QDQ and FP16 models natively).

## Protocol Surface & Limits

- **Supported RPCs**: `ServerLive`, `ServerReady`, `ServerMetadata`, `ModelReady`, `ModelMetadata`, `ModelConfig`, `RepositoryIndex`, `RepositoryModelLoad`, `RepositoryModelUnload`, `ModelInfer`, `ModelStreamInfer`, `SystemSharedMemoryStatus`, `SystemSharedMemoryRegister`, `SystemSharedMemoryUnregister`.
- **Unsupported RPCs / features** (return gRPC `UNIMPLEMENTED`): `ModelStatistics`, `CudaSharedMemory*`, `TraceSetting`, `LogSettings`, HTTP/REST endpoints, and typed `InferTensorContents` fields (always send binary `raw_input_contents` or system shared memory; `tritonclient.grpc` does this by default).
- **Supported tensor dtypes**: `BOOL`, `UINT8`, `UINT16`, `UINT32`, `UINT64`, `INT8`, `INT16`, `INT32`, `INT64`, `FP16`, `BF16`, `FP32`, `FP64` (no `BYTES`/string tensors).
- **Max gRPC message size**: `128 MiB` (use `/dev/shm` for larger payloads).
- **Checkpoint / restore & subcontainers**: Containers with `dev.asl.inference=true` do not support checkpoint/restore and cannot run as `--network container:<id>` subcontainers.

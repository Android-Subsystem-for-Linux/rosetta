//! Shared test harnesses for `asl_inference` unit and integration tests.

mod e2e;
mod stream;
mod unit;
mod virtual_dir;

use std::{
    collections::HashMap,
    fs::{self, File},
    io::Write,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use asl_dbus_contracts::{
    Errno, errno_with_msg,
    inference::{INFERENCE_OBJECT_PATH, InferenceProxy},
    shm::{SHM_OBJECT_PATH, ShmInterface, ShmService, ShmSinkProxy},
};
use asl_foundation::sync::MutexUnpoisonExt;
use hyper_util::rt::TokioIo;
use rustix::fs::{MemfdFlags, memfd_create};
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use crate::{
    backend::{
        EngineError, InferInput, InferOutput, InferOutputRequest, InferenceEngine, InputData,
        LoadOptions, LoadedModel, OutputData, OutputPlan, SessionPool, plan_requested_outputs,
        resolve_instance_count,
    },
    proto::{
        TensorDType, TensorMeta, infer_model_config,
        inference::{
            DataType, InferParameter, ModelConfig,
            grpc_inference_service_client::GrpcInferenceServiceClient, infer_parameter,
        },
    },
    repo::{StagedModel, StagedModelPayload},
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Short temp directory under `/tmp` to stay well under Unix `sun_path` limits.
pub(super) struct ShortTempDir(PathBuf);

impl ShortTempDir {
    pub(super) fn new(tag: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/asli-{}-{tag}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create short temp dir");
        Self(dir)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
pub(super) struct OutputPathStats {
    pub(super) zero_copy_writes: AtomicUsize,
    pub(super) direct_copy_writes: AtomicUsize,
    pub(super) raw_writes: AtomicUsize,
}

pub(super) struct ConcurrencyTracker {
    pub(super) active: AtomicUsize,
    pub(super) peak: AtomicUsize,
    pub(super) barrier: Option<Arc<Barrier>>,
}

impl ConcurrencyTracker {
    pub(super) fn new(barrier: Option<Arc<Barrier>>) -> Arc<Self> {
        Arc::new(Self {
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            barrier,
        })
    }

    fn enter(self: &Arc<Self>) -> ActiveConcurrencyGuard {
        let now = self.active.fetch_add(1, Ordering::AcqRel) + 1;
        let mut prev = self.peak.load(Ordering::Acquire);
        while now > prev {
            match self
                .peak
                .compare_exchange_weak(prev, now, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }
        ActiveConcurrencyGuard {
            tracker: Arc::clone(self),
        }
    }
}

struct ActiveConcurrencyGuard {
    tracker: Arc<ConcurrencyTracker>,
}

impl Drop for ActiveConcurrencyGuard {
    fn drop(&mut self) {
        self.tracker.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Deterministic mock model multiplying FP32 inputs by `scale` (encoded as 4-byte LE float inside
/// the dummy `model.onnx` file), backed by [`SessionPool`] and [`plan_requested_outputs`].
pub(super) struct ScaleModel {
    name: String,
    version: String,
    scale: f32,
    delay: Duration,
    inputs: Vec<TensorMeta>,
    outputs: Vec<TensorMeta>,
    config: ModelConfig,
    sessions: SessionPool<usize>,
    output_stats: Option<Arc<OutputPathStats>>,
    concurrency: Option<Arc<ConcurrencyTracker>>,
}

impl LoadedModel for ScaleModel {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn active_backend(&self) -> &str {
        "BACKEND_MOCK"
    }

    fn inputs(&self) -> &[TensorMeta] {
        &self.inputs
    }

    fn outputs(&self) -> &[TensorMeta] {
        &self.outputs
    }

    fn config(&self) -> &ModelConfig {
        &self.config
    }

    fn run(
        &self,
        inputs: &[InferInput<'_>],
        requested_outputs: &[InferOutputRequest<'_>],
    ) -> Result<Vec<InferOutput>, EngineError> {
        let inp = inputs
            .first()
            .ok_or_else(|| EngineError::InvalidArgument("missing input".to_owned()))?;
        // SAFETY: `infer.rs` validated disjoint shm spans before calling `run`.
        let planned =
            unsafe { plan_requested_outputs(&self.name, &self.outputs, requested_outputs) }?;

        let _lease = self.sessions.checkout();
        let _active = self.concurrency.as_ref().map(ConcurrencyTracker::enter);
        if let Some(tracker) = &self.concurrency
            && let Some(barrier) = &tracker.barrier
        {
            barrier.wait();
        }
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }

        let raw_copy: Vec<u8> = match inp.data {
            InputData::Raw(slice) => slice.to_vec(),
            InputData::Shm { ptr, len } => {
                let mut buf = vec![0u8; len];
                if len > 0 {
                    // SAFETY: `ptr` is backed by a shrink-sealed `MmapRaw` kept alive for `run`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(ptr, buf.as_mut_ptr(), len);
                    }
                }
                buf
            }
        };

        let mut prepared: Vec<Vec<u8>> = Vec::with_capacity(planned.len());
        for (idx, item) in planned.iter().enumerate() {
            let factor = self.scale + idx as f32;
            let mut out_bytes = Vec::with_capacity(raw_copy.len());
            for &chunk in raw_copy.as_chunks::<4>().0 {
                let val = f32::from_le_bytes(chunk);
                out_bytes.extend_from_slice(&(val * factor).to_le_bytes());
            }
            if let OutputPlan::ShmDirectCopy { byte_size, .. } = item.plan
                && out_bytes.len() > byte_size
            {
                return Err(EngineError::InvalidArgument(format!(
                    "output {:?} produced {} bytes exceeding shared_memory_byte_size {byte_size}",
                    item.name,
                    out_bytes.len()
                )));
            }
            prepared.push(out_bytes);
        }

        let mut results = Vec::with_capacity(planned.len());
        for (item, out_bytes) in planned.into_iter().zip(prepared) {
            let data = match item.plan {
                OutputPlan::ShmZeroCopy {
                    ptr,
                    expected_bytes,
                    ..
                } => {
                    if out_bytes.len() != expected_bytes {
                        return Err(EngineError::InvalidArgument(format!(
                            "output {:?} byte size {} != expected static size {expected_bytes}",
                            item.name,
                            out_bytes.len()
                        )));
                    }
                    // SAFETY: `ptr` is validated in-bounds, aligned, and disjoint inside `MmapRaw`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(out_bytes.as_ptr(), ptr, out_bytes.len());
                    }
                    if let Some(stats) = &self.output_stats {
                        stats.zero_copy_writes.fetch_add(1, Ordering::Relaxed);
                    }
                    OutputData::ShmWritten {
                        byte_len: out_bytes.len(),
                    }
                }
                OutputPlan::ShmDirectCopy {
                    region,
                    offset,
                    byte_size: _,
                } => {
                    // SAFETY: Disjointness and capacity were validated above.
                    unsafe { region.write_disjoint(offset, &out_bytes) }
                        .map_err(|err| EngineError::InvalidArgument(err.to_string()))?;
                    if let Some(stats) = &self.output_stats {
                        stats.direct_copy_writes.fetch_add(1, Ordering::Relaxed);
                    }
                    OutputData::ShmWritten {
                        byte_len: out_bytes.len(),
                    }
                }
                OutputPlan::Raw => {
                    if let Some(stats) = &self.output_stats {
                        stats.raw_writes.fetch_add(1, Ordering::Relaxed);
                    }
                    OutputData::Raw(out_bytes)
                }
            };
            results.push(InferOutput {
                name: item.name.to_owned(),
                dtype: TensorDType::Fp32,
                shape: inp.shape.to_vec(),
                data,
            });
        }
        Ok(results)
    }
}

pub(super) struct MockEngine {
    pub(super) delay: Duration,
    pub(super) output_stats: Option<Arc<OutputPathStats>>,
    pub(super) concurrency: Option<Arc<ConcurrencyTracker>>,
}

impl MockEngine {
    pub(super) fn with_delay(delay: Duration) -> Self {
        Self {
            delay,
            output_stats: None,
            concurrency: None,
        }
    }
}

fn dtype_from_model_config(raw: i32) -> TensorDType {
    match DataType::try_from(raw).unwrap_or(DataType::TypeFp32) {
        DataType::TypeBool => TensorDType::Bool,
        DataType::TypeUint8 => TensorDType::Uint8,
        DataType::TypeUint16 => TensorDType::Uint16,
        DataType::TypeUint32 => TensorDType::Uint32,
        DataType::TypeUint64 => TensorDType::Uint64,
        DataType::TypeInt8 => TensorDType::Int8,
        DataType::TypeInt16 => TensorDType::Int16,
        DataType::TypeInt32 => TensorDType::Int32,
        DataType::TypeInt64 => TensorDType::Int64,
        DataType::TypeFp16 => TensorDType::Fp16,
        DataType::TypeBf16 => TensorDType::Bf16,
        DataType::TypeFp64 => TensorDType::Fp64,
        _ => TensorDType::Fp32,
    }
}

impl InferenceEngine for MockEngine {
    fn load_model(
        &self,
        staged: StagedModel,
        _options: &LoadOptions,
    ) -> Result<Arc<dyn LoadedModel>, EngineError> {
        let instance_count = resolve_instance_count(staged.config.as_ref())?;
        let bytes = match &staged.payload {
            StagedModelPayload::InMemory(b) => b.clone(),
            StagedModelPayload::StagedDir { model_file, .. } => fs::read(model_file)
                .map_err(|err| EngineError::Runtime(format!("read staged model: {err}")))?,
        };
        if bytes.len() < 4 {
            return Err(EngineError::Runtime("mock model too short".to_owned()));
        }
        let scale = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let inputs = staged
            .config
            .as_ref()
            .filter(|c| !c.input.is_empty())
            .map(|c| {
                c.input
                    .iter()
                    .map(|i| TensorMeta {
                        name: i.name.clone(),
                        dtype: dtype_from_model_config(i.data_type),
                        shape: i.dims.clone(),
                    })
                    .collect()
            })
            .unwrap_or_else(|| {
                vec![TensorMeta {
                    name: "input".to_owned(),
                    dtype: TensorDType::Fp32,
                    shape: vec![1, 4],
                }]
            });
        let outputs = staged
            .config
            .as_ref()
            .filter(|c| !c.output.is_empty())
            .map(|c| {
                c.output
                    .iter()
                    .map(|o| TensorMeta {
                        name: o.name.clone(),
                        dtype: dtype_from_model_config(o.data_type),
                        shape: o.dims.clone(),
                    })
                    .collect()
            })
            .unwrap_or_else(|| {
                vec![TensorMeta {
                    name: "output".to_owned(),
                    dtype: TensorDType::Fp32,
                    shape: vec![1, 4],
                }]
            });
        let config = staged
            .config
            .unwrap_or_else(|| infer_model_config(&staged.name, &inputs, &outputs));
        Ok(Arc::new(ScaleModel {
            name: staged.name,
            version: staged.version,
            scale,
            delay: self.delay,
            inputs,
            outputs,
            config,
            sessions: SessionPool::new((0..instance_count).collect()),
            output_stats: self.output_stats.clone(),
            concurrency: self.concurrency.clone(),
        }))
    }

    fn trim_idle(&self) {}
}

pub(super) fn encode_f32s(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub(super) fn decode_f32s(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| f32::from_le_bytes(c))
        .collect()
}

pub(super) fn new_client_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("client runtime")
}

pub(super) fn write_mock_model(
    models_dir: &Path,
    name: &str,
    version: &str,
    scale: f32,
) -> PathBuf {
    let dir = models_dir.join(name).join(version);
    fs::create_dir_all(&dir).expect("mkdir model version");
    let file = dir.join("model.onnx");
    fs::write(&file, scale.to_le_bytes()).expect("write mock model");
    file
}

pub(super) fn write_model_config(models_dir: &Path, name: &str, pbtxt: &str) {
    let dir = models_dir.join(name);
    fs::create_dir_all(&dir).expect("mkdir model root");
    fs::write(dir.join("config.pbtxt"), pbtxt).expect("write config.pbtxt");
}

pub(super) fn shm_params(name: &str, bytes: i64) -> HashMap<String, InferParameter> {
    let mut m = HashMap::new();
    m.insert(
        "shared_memory_region".to_owned(),
        InferParameter {
            parameter_choice: Some(infer_parameter::ParameterChoice::StringParam(
                name.to_owned(),
            )),
        },
    );
    m.insert(
        "shared_memory_byte_size".to_owned(),
        InferParameter {
            parameter_choice: Some(infer_parameter::ParameterChoice::Int64Param(bytes)),
        },
    );
    m
}

pub(super) fn shm_params_with_offset(
    name: &str,
    offset: i64,
    bytes: i64,
) -> HashMap<String, InferParameter> {
    let mut m = shm_params(name, bytes);
    m.insert(
        "shared_memory_offset".to_owned(),
        InferParameter {
            parameter_choice: Some(infer_parameter::ParameterChoice::Int64Param(offset)),
        },
    );
    m
}

pub(super) async fn connect_grpc_uds(socket_path: PathBuf) -> GrpcInferenceServiceClient<Channel> {
    let channel = Endpoint::try_from("http://[::]:50051")
        .expect("valid dummy endpoint")
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = socket_path.clone();
            async move {
                let stream = UnixStream::connect(path).await?;
                Ok::<_, std::io::Error>(TokioIo::new(stream))
            }
        }))
        .await
        .expect("connect gRPC UDS");
    GrpcInferenceServiceClient::new(channel)
}

/// Simulates Sentry's `godbus` side: connects to `<hex16>/dbus.sock`, exports `dev.asl.Shm1`,
/// calls `dev.asl.Inference1.Attach()`, and on `Lookup(req_id, key)` synchronously calls
/// `dev.asl.ShmSink1.Deliver(req_id, dup_fd)` before returning from `Lookup`.
pub(super) struct FakeSentryShm {
    files: Mutex<HashMap<String, File>>,
    conn: Mutex<Option<zbus::Connection>>,
}

impl FakeSentryShm {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            files: Mutex::new(HashMap::new()),
            conn: Mutex::new(None),
        })
    }

    pub(super) fn insert_memfd(&self, key: &str, initial: &[u8]) -> File {
        let mut file = create_test_shm_file(key, initial.len());
        file.write_all(initial).expect("write test shm");
        file.flush().expect("flush test shm");
        let clone = file.try_clone().expect("clone test shm file");
        self.files.lock_unpoison().insert(key.to_owned(), file);
        clone
    }

    pub(super) async fn connect_and_attach(self: &Arc<Self>, dbus_sock: &Path) -> zbus::Connection {
        let std_stream =
            std::os::unix::net::UnixStream::connect(dbus_sock).expect("dial dbus.sock");
        std_stream.set_nonblocking(true).expect("nonblocking");
        let iface = ShmInterface::new(Arc::clone(self) as Arc<dyn ShmService>);
        let conn = zbus::connection::Builder::unix_stream(std_stream)
            .p2p()
            .serve_at(SHM_OBJECT_PATH, iface)
            .build()
            .await
            .expect("P2P D-Bus client build");
        *self.conn.lock_unpoison() = Some(conn.clone());

        let proxy = InferenceProxy::builder(&conn)
            .path(INFERENCE_OBJECT_PATH)
            .build()
            .await
            .expect("build InferenceProxy");
        proxy.attach().await.expect("Inference1.Attach");
        conn
    }
}

#[async_trait::async_trait]
impl ShmService for FakeSentryShm {
    async fn lookup(&self, req_id: u64, key: String) -> asl_dbus_contracts::Result<()> {
        let dup_fd: OwnedFd = {
            let guard = self.files.lock_unpoison();
            let file = guard
                .get(&key)
                .ok_or_else(|| errno_with_msg(Errno::ENOENT, format!("missing shm {key}")))?;
            file.try_clone()
                .map_err(|e| errno_with_msg(Errno::EIO, e.to_string()))?
                .into()
        };
        let conn = self
            .conn
            .lock_unpoison()
            .clone()
            .ok_or_else(|| errno_with_msg(Errno::EIO, "not connected"))?;
        let sink = ShmSinkProxy::builder(&conn)
            .build()
            .await
            .map_err(|e| errno_with_msg(Errno::EIO, e.to_string()))?;
        sink.deliver(req_id, dup_fd.into())
            .await
            .map_err(|e| errno_with_msg(Errno::EIO, e.to_string()))?;
        Ok(())
    }
}

pub(super) fn create_test_shm_file(name: &str, len: usize) -> File {
    let fd =
        memfd_create(name, MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).expect("memfd_create");
    let file = File::from(fd);
    file.set_len(len as u64).expect("ftruncate memfd");
    file
}

/// Sends a raw HTTP/2 `ServerLive` request over UDS with a caller-supplied `:authority`
/// header and returns the stream-1 response frame type (`0x01` HEADERS, `0x03` RST_STREAM).
pub(super) async fn probe_h2_uds_authority(grpc_sock: &Path, authority: &str) -> u8 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn push_literal_hdr(buf: &mut Vec<u8>, name: &[u8], value: &[u8]) {
        buf.push(0x00);
        buf.push(name.len() as u8);
        buf.extend_from_slice(name);
        buf.push(value.len() as u8);
        buf.extend_from_slice(value);
    }

    let mut stream = tokio::net::UnixStream::connect(grpc_sock)
        .await
        .expect("connect uds");
    stream
        .write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00\x00\x04\x00\x00\x00\x00\x00")
        .await
        .unwrap();

    let mut hpack = Vec::new();
    hpack.push(0x83); // :method POST
    hpack.push(0x86); // :scheme http
    push_literal_hdr(
        &mut hpack,
        b":path",
        b"/inference.GRPCInferenceService/ServerLive",
    );
    push_literal_hdr(&mut hpack, b":authority", authority.as_bytes());
    push_literal_hdr(&mut hpack, b"content-type", b"application/grpc");
    push_literal_hdr(&mut hpack, b"te", b"trailers");

    let len = hpack.len();
    let mut frame = vec![
        ((len >> 16) & 0xff) as u8,
        ((len >> 8) & 0xff) as u8,
        (len & 0xff) as u8,
        0x01, // HEADERS
        0x04, // END_HEADERS
        0,
        0,
        0,
        1,
    ];
    frame.extend_from_slice(&hpack);
    // 9-byte HTTP/2 DATA header (len=5, type=0, flags=END_STREAM, stream=1) + 5-byte empty gRPC frame.
    frame.extend_from_slice(&[0, 0, 5, 0x00, 0x01, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
    stream.write_all(&frame).await.unwrap();

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut hdr = [0u8; 9];
        tokio::time::timeout_at(deadline, stream.read_exact(&mut hdr))
            .await
            .expect("h2 frame timeout")
            .expect("read h2 frame header");
        let payload_len = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
        let frame_type = hdr[3];
        let flags = hdr[4];
        let stream_id = u32::from_be_bytes([hdr[5] & 0x7f, hdr[6], hdr[7], hdr[8]]);
        let mut payload = vec![0u8; payload_len];
        if payload_len > 0 {
            tokio::time::timeout_at(deadline, stream.read_exact(&mut payload))
                .await
                .expect("h2 payload timeout")
                .expect("read h2 payload");
        }
        if frame_type == 0x04 && (flags & 0x01) == 0 {
            stream
                .write_all(&[0, 0, 0, 0x04, 0x01, 0, 0, 0, 0])
                .await
                .unwrap();
            continue;
        }
        if stream_id == 1 && (frame_type == 0x01 || frame_type == 0x03) {
            return frame_type;
        }
    }
}

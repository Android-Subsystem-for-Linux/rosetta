use std::{
    collections::HashMap,
    fs::{self, File},
    io::Write,
    os::fd::OwnedFd,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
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
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use crate::{
    backend::{
        BackendCapabilities, EngineError, InferInput, InferOutput, InferenceEngine, LoadOptions,
        LoadedModel,
    },
    proto::{
        TensorDType, TensorMeta, infer_model_config,
        inference::{
            InferParameter, InferTensorContents, ModelConfig, ModelConfigRequest,
            ModelInferRequest, ModelMetadataRequest, ModelReadyRequest, ModelRepositoryParameter,
            RepositoryIndexRequest, RepositoryModelLoadRequest, RepositoryModelUnloadRequest,
            ServerLiveRequest, ServerMetadataRequest, ServerReadyRequest,
            SystemSharedMemoryRegisterRequest, SystemSharedMemoryStatusRequest,
            SystemSharedMemoryUnregisterRequest,
            grpc_inference_service_client::GrpcInferenceServiceClient,
            infer_parameter,
            model_infer_request::{InferInputTensor, InferRequestedOutputTensor},
            model_repository_parameter,
        },
        parse_model_config_pbtxt,
    },
    repo::{RepoError, StagedModel, StagedModelPayload, stage_model_from_repo},
    server::InferenceServer,
    shm::{ShmRegion, normalize_shm_key},
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Short temp directory under `/tmp` to stay well under macOS 104 B / Android 108 B `sun_path`.
struct ShortTempDir(PathBuf);

impl ShortTempDir {
    fn new(tag: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/asli-{}-{tag}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create short temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Deterministic mock model multiplying FP32 inputs by `scale` (encoded as 4-byte LE float inside
/// the dummy `model.onnx` file), with optional delay for concurrency / hot-reload tests.
struct ScaleModel {
    name: String,
    version: String,
    scale: f32,
    delay: Duration,
    inputs: Vec<TensorMeta>,
    outputs: Vec<TensorMeta>,
    config: ModelConfig,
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
        requested_outputs: &[String],
    ) -> Result<Vec<InferOutput>, EngineError> {
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        let inp = inputs
            .first()
            .ok_or_else(|| EngineError::InvalidArgument("missing input".to_owned()))?;
        let mut out_bytes = Vec::with_capacity(inp.bytes.len());
        for &chunk in inp.bytes.as_chunks::<4>().0 {
            let val = f32::from_le_bytes(chunk);
            out_bytes.extend_from_slice(&(val * self.scale).to_le_bytes());
        }
        let mut results = Vec::with_capacity(requested_outputs.len());
        for out_name in requested_outputs {
            results.push(InferOutput {
                name: out_name.clone(),
                dtype: TensorDType::Fp32,
                shape: inp.shape.to_vec(),
                bytes: out_bytes.clone(),
            });
        }
        Ok(results)
    }
}

struct MockEngine {
    delay: Duration,
}

impl InferenceEngine for MockEngine {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            ort_library_path: "/mock/libonnxruntime.so".to_owned(),
            backends: vec!["BACKEND_MOCK".to_owned()],
        }
    }

    fn load_model(
        &self,
        staged: StagedModel,
        _options: &LoadOptions,
    ) -> Result<Arc<dyn LoadedModel>, EngineError> {
        let bytes = match &staged.payload {
            StagedModelPayload::InMemory(b) => b.clone(),
            StagedModelPayload::StagedDir { model_file, .. } => fs::read(model_file)
                .map_err(|err| EngineError::Runtime(format!("read staged model: {err}")))?,
        };
        if bytes.len() < 4 {
            return Err(EngineError::Runtime("mock model too short".to_owned()));
        }
        let scale = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let inputs = vec![TensorMeta {
            name: "input".to_owned(),
            dtype: TensorDType::Fp32,
            shape: vec![1, 4],
        }];
        let outputs = vec![TensorMeta {
            name: "output".to_owned(),
            dtype: TensorDType::Fp32,
            shape: vec![1, 4],
        }];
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
        }))
    }

    fn trim_idle(&self) {}
}

fn write_mock_model(models_dir: &Path, name: &str, version: &str, scale: f32) -> PathBuf {
    let dir = models_dir.join(name).join(version);
    fs::create_dir_all(&dir).expect("mkdir model version");
    let file = dir.join("model.onnx");
    fs::write(&file, scale.to_le_bytes()).expect("write mock model");
    file
}

async fn connect_grpc_uds(socket_path: PathBuf) -> GrpcInferenceServiceClient<Channel> {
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
struct FakeSentryShm {
    files: Mutex<HashMap<String, File>>,
    conn: Mutex<Option<zbus::Connection>>,
}

impl FakeSentryShm {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            files: Mutex::new(HashMap::new()),
            conn: Mutex::new(None),
        })
    }

    fn insert_memfd(&self, key: &str, initial: &[u8]) -> File {
        let mut file = create_test_shm_file(key, initial.len());
        file.write_all(initial).expect("write test shm");
        file.flush().expect("flush test shm");
        let clone = file.try_clone().expect("clone test shm file");
        self.files.lock_unpoison().insert(key.to_owned(), file);
        clone
    }

    async fn connect_and_attach(self: &Arc<Self>, dbus_sock: &Path) -> zbus::Connection {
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

#[cfg(any(target_os = "linux", target_os = "android"))]
fn create_test_shm_file(name: &str, len: usize) -> File {
    use rustix::fs::{MemfdFlags, memfd_create};
    let fd =
        memfd_create(name, MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).expect("memfd_create");
    let file = File::from(fd);
    file.set_len(len as u64).expect("ftruncate memfd");
    file
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn create_test_shm_file(name: &str, len: usize) -> File {
    let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(format!("/tmp/asli-shm-{}-{name}-{id}", std::process::id()));
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&path)
        .expect("create temp shm backing file");
    let _ = fs::remove_file(&path);
    file.set_len(len as u64).expect("set_len temp shm file");
    file
}

#[test]
fn shm_key_normalization_and_validation() {
    assert_eq!(normalize_shm_key("/mb_in").unwrap(), "mb_in");
    assert_eq!(normalize_shm_key("mb_in").unwrap(), "mb_in");
    for bad in [
        "", "/", "//mb_in", ".", "..", "/..", "a/b", "/a/b", "a\\b", "a\0b",
    ] {
        assert!(
            normalize_shm_key(bad).is_err(),
            "expected shm key {bad:?} to be rejected"
        );
    }
}

#[test]
fn pbtxt_config_parses_via_prost_reflect() {
    let cfg = parse_model_config_pbtxt(
        r#"
        name: "mobilenetv2"
        platform: "onnxruntime_onnx"
        max_batch_size: 0
        input [{ name: "input" data_type: TYPE_FP32 dims: [1, 3, 224, 224] }]
        output [{ name: "output" data_type: TYPE_FP32 dims: [1, 1000] }]
        "#,
    )
    .expect("parse pbtxt");
    assert_eq!(cfg.name, "mobilenetv2");
    assert_eq!(cfg.input.len(), 1);
    assert_eq!(cfg.input[0].dims, vec![1, 3, 224, 224]);
    assert_eq!(cfg.output[0].dims, vec![1, 1000]);
}

#[test]
fn repo_rejects_traversal_and_symlinks_and_isolates_from_ftruncate() {
    let tmp = ShortTempDir::new("repo");
    let models = tmp.path().join("models");
    let staging = tmp.path().join("staging");
    let outside = tmp.path().join("outside.onnx");
    fs::write(&outside, 7.0f32.to_le_bytes()).unwrap();

    // Symlink escape inside version dir must be rejected.
    let sym_dir = models.join("sym_model").join("1");
    fs::create_dir_all(&sym_dir).unwrap();
    symlink(&outside, sym_dir.join("model.onnx")).unwrap();
    assert!(matches!(
        stage_model_from_repo(&models, &staging, "c1", "sym_model"),
        Err(RepoError::UnsafePath { .. })
    ));

    // Path traversal names must be rejected.
    for bad in ["", ".", "..", "../etc", "a/b", "a\\b", "x\0y"] {
        assert!(matches!(
            stage_model_from_repo(&models, &staging, "c1", bad),
            Err(RepoError::InvalidName { .. })
        ));
    }

    // Truncating the container-writable file after staging must not affect the staged payload.
    let model_file = write_mock_model(&models, "safe", "1", 3.5);
    let staged = stage_model_from_repo(&models, &staging, "c1", "safe").expect("stage safe model");
    File::create(&model_file).unwrap().set_len(0).unwrap();
    match &staged.payload {
        StagedModelPayload::InMemory(bytes) => assert_eq!(bytes, &3.5f32.to_le_bytes()),
        StagedModelPayload::StagedDir { .. } => panic!("expected InMemory payload"),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn shm_region_applies_shrink_seal_blocking_ftruncate() {
    let file = create_test_shm_file("seal_test", 4096);
    let guest_view = file.try_clone().expect("clone guest handle");
    let region = ShmRegion::from_memfd(
        "r1".to_owned(),
        "/seal_test".to_owned(),
        file.into(),
        0,
        4096,
    )
    .expect("register sealed memfd");

    // Guest ftruncate(0) must fail with EPERM instead of causing host SIGBUS.
    let err = guest_view.set_len(0).expect_err("ftruncate(0) must fail");
    assert_eq!(err.raw_os_error(), Some(libc::EPERM));
    assert_eq!(region.slice(0, 16).unwrap().len(), 16);
}

#[test]
fn end_to_end_grpc_raw_shm_bidirectional_dbus_isolation_and_hot_reload() {
    let tmp = ShortTempDir::new("e2e");
    let models_a = tmp.path().join("ma");
    let models_b = tmp.path().join("mb");
    let staging = tmp.path().join("st");
    let sock_a = tmp.path().join("a.sock");
    let dbus_a = tmp.path().join("a.dbus");
    let sock_b = tmp.path().join("b.sock");
    let dbus_b = tmp.path().join("b.dbus");

    write_mock_model(&models_a, "demo", "1", 2.0);
    write_mock_model(&models_b, "demo", "1", 10.0);

    let engine = Arc::new(MockEngine {
        delay: Duration::from_millis(25),
    });
    let server = InferenceServer::start(engine).expect("start server");
    assert!(server.is_idle());

    server
        .bind_container(
            "aaaa1111aaaa1111".to_owned(),
            sock_a.clone(),
            dbus_a.clone(),
            models_a.clone(),
            staging.clone(),
        )
        .expect("bind A");
    server
        .bind_container(
            "bbbb2222bbbb2222".to_owned(),
            sock_b.clone(),
            dbus_b.clone(),
            models_b,
            staging,
        )
        .expect("bind B");
    assert!(!server.is_idle());

    let client_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("client runtime");
    client_rt.block_on(async {
        // Attach simulated Sentry P2P D-Bus peers for both containers.
        let sentry_a = FakeSentryShm::new();
        let sentry_b = FakeSentryShm::new();
        let _conn_a = sentry_a.connect_and_attach(&dbus_a).await;
        let _conn_b = sentry_b.connect_and_attach(&dbus_b).await;

        let mut client_a = connect_grpc_uds(sock_a).await;
        let mut client_b = connect_grpc_uds(sock_b).await;

        // 1. Metadata & Liveness
        assert!(
            client_a
                .server_live(ServerLiveRequest {})
                .await
                .unwrap()
                .into_inner()
                .live
        );
        assert!(
            client_a
                .server_ready(ServerReadyRequest {})
                .await
                .unwrap()
                .into_inner()
                .ready
        );
        let meta = client_a
            .server_metadata(ServerMetadataRequest {})
            .await
            .unwrap()
            .into_inner();
        assert_eq!(meta.name, "asl-inference");
        assert!(meta.extensions.contains(&"system_shared_memory".to_owned()));

        // 2. Load same model name in both isolated containers
        let mut load_params = HashMap::new();
        load_params.insert(
            "backend".to_owned(),
            ModelRepositoryParameter {
                parameter_choice: Some(model_repository_parameter::ParameterChoice::StringParam(
                    "auto".to_owned(),
                )),
            },
        );
        client_a
            .repository_model_load(RepositoryModelLoadRequest {
                repository_name: String::new(),
                model_name: "demo".to_owned(),
                parameters: load_params.clone(),
            })
            .await
            .expect("load A");
        client_b
            .repository_model_load(RepositoryModelLoadRequest {
                repository_name: String::new(),
                model_name: "demo".to_owned(),
                parameters: load_params,
            })
            .await
            .expect("load B");

        assert!(
            client_a
                .model_ready(ModelReadyRequest {
                    name: "demo".to_owned(),
                    version: String::new()
                })
                .await
                .unwrap()
                .into_inner()
                .ready
        );
        let mmeta = client_a
            .model_metadata(ModelMetadataRequest {
                name: "demo".to_owned(),
                version: String::new(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(mmeta.platform, "onnxruntime_onnx");
        let mcfg = client_a
            .model_config(ModelConfigRequest {
                name: "demo".to_owned(),
                version: String::new(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(mcfg.config.unwrap().name, "demo");
        let idx = client_a
            .repository_index(RepositoryIndexRequest {
                repository_name: String::new(),
                ready: true,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(idx.models.len(), 1);
        assert_eq!(idx.models[0].state, "READY");

        // 3. Raw inference isolation: A multiplies by 2.0, B multiplies by 10.0
        let input_floats: [f32; 4] = [1.0, 2.0, 3.0, 4.0];
        let raw_in: Vec<u8> = input_floats.iter().flat_map(|v| v.to_le_bytes()).collect();
        let req_raw = ModelInferRequest {
            model_name: "demo".to_owned(),
            model_version: String::new(),
            id: "r1".to_owned(),
            parameters: HashMap::new(),
            inputs: vec![InferInputTensor {
                name: "input".to_owned(),
                datatype: "FP32".to_owned(),
                shape: vec![1, 4],
                parameters: HashMap::new(),
                contents: None,
            }],
            outputs: vec![InferRequestedOutputTensor {
                name: "output".to_owned(),
                parameters: HashMap::new(),
            }],
            raw_input_contents: vec![raw_in.clone()],
        };
        let resp_a = client_a
            .model_infer(req_raw.clone())
            .await
            .unwrap()
            .into_inner();
        let resp_b = client_b.model_infer(req_raw).await.unwrap().into_inner();
        let out_a: Vec<f32> = resp_a.raw_output_contents[0]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| f32::from_le_bytes(c))
            .collect();
        let out_b: Vec<f32> = resp_b.raw_output_contents[0]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| f32::from_le_bytes(c))
            .collect();
        assert_eq!(out_a, vec![2.0, 4.0, 6.0, 8.0]);
        assert_eq!(out_b, vec![10.0, 20.0, 30.0, 40.0]);

        // 4. Reject typed InferTensorContents with UNIMPLEMENTED
        let typed_err = client_a
            .model_infer(ModelInferRequest {
                model_name: "demo".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![1, 4],
                    contents: Some(InferTensorContents {
                        fp32_contents: vec![1.0, 2.0, 3.0, 4.0],
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .await
            .expect_err("typed contents must be UNIMPLEMENTED");
        assert_eq!(typed_err.code(), tonic::Code::Unimplemented);

        // 5. Zero-copy /dev/shm over bidirectional P2P D-Bus (with leading '/' POSIX key, same key
        //    in A and B, verifying zero cross-container crosstalk + byte_size == 0 & overlap rejection).
        let guest_in_a = sentry_a.insert_memfd("mb_in", &raw_in);
        let guest_out_a = sentry_a.insert_memfd("mb_out", &[0u8; 16]);
        let _guest_in_b = sentry_b.insert_memfd("mb_in", &raw_in);

        // byte_size == 0 must fail with INVALID_ARGUMENT
        let zero_err = client_a
            .system_shared_memory_register(SystemSharedMemoryRegisterRequest {
                name: "bad".to_owned(),
                key: "/mb_in".to_owned(),
                offset: 0,
                byte_size: 0,
            })
            .await
            .expect_err("byte_size == 0 rejected");
        assert_eq!(zero_err.code(), tonic::Code::InvalidArgument);

        client_a
            .system_shared_memory_register(SystemSharedMemoryRegisterRequest {
                name: "in_reg".to_owned(),
                key: "/mb_in".to_owned(),
                offset: 0,
                byte_size: 16,
            })
            .await
            .expect("register in_reg A");
        client_a
            .system_shared_memory_register(SystemSharedMemoryRegisterRequest {
                name: "out_reg".to_owned(),
                key: "/mb_out".to_owned(),
                offset: 0,
                byte_size: 16,
            })
            .await
            .expect("register out_reg A");
        client_b
            .system_shared_memory_register(SystemSharedMemoryRegisterRequest {
                name: "in_reg".to_owned(),
                key: "/mb_in".to_owned(),
                offset: 0,
                byte_size: 16,
            })
            .await
            .expect("register in_reg B");

        let status_a = client_a
            .system_shared_memory_status(SystemSharedMemoryStatusRequest {
                name: String::new(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(status_a.regions.len(), 2);

        let shm_params = |name: &str, bytes: i64| -> HashMap<String, InferParameter> {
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
        };

        // Overlapping input & output on same shm region must be rejected.
        let overlap_err = client_a
            .model_infer(ModelInferRequest {
                model_name: "demo".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![1, 4],
                    parameters: shm_params("in_reg", 16),
                    contents: None,
                }],
                outputs: vec![InferRequestedOutputTensor {
                    name: "output".to_owned(),
                    parameters: shm_params("in_reg", 16),
                }],
                ..Default::default()
            })
            .await
            .expect_err("overlapping shm spans must be rejected");
        assert_eq!(overlap_err.code(), tonic::Code::InvalidArgument);

        // Valid shm -> shm inference leaves raw_output_contents empty and writes output memfd.
        let shm_resp = client_a
            .model_infer(ModelInferRequest {
                model_name: "demo".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![1, 4],
                    parameters: shm_params("in_reg", 16),
                    contents: None,
                }],
                outputs: vec![InferRequestedOutputTensor {
                    name: "output".to_owned(),
                    parameters: shm_params("out_reg", 16),
                }],
                ..Default::default()
            })
            .await
            .expect("shm infer")
            .into_inner();
        assert!(shm_resp.raw_output_contents.is_empty());
        let mut out_buf = [0u8; 16];
        use std::io::{Read, Seek, SeekFrom};
        let mut guest_out_reader = guest_out_a;
        guest_out_reader.seek(SeekFrom::Start(0)).unwrap();
        guest_out_reader.read_exact(&mut out_buf).unwrap();
        let shm_out: Vec<f32> = out_buf
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| f32::from_le_bytes(c))
            .collect();
        assert_eq!(shm_out, vec![2.0, 4.0, 6.0, 8.0]);

        // 6. Concurrent hot-reload + in-flight inference must both succeed without UAF.
        write_mock_model(&models_a, "demo", "2", 5.0);
        let mut client_a_infer = client_a.clone();
        let infer_task = tokio::spawn(async move {
            client_a_infer
                .model_infer(ModelInferRequest {
                    model_name: "demo".to_owned(),
                    inputs: vec![InferInputTensor {
                        name: "input".to_owned(),
                        datatype: "FP32".to_owned(),
                        shape: vec![1, 4],
                        parameters: shm_params("in_reg", 16),
                        contents: None,
                    }],
                    outputs: vec![InferRequestedOutputTensor {
                        name: "output".to_owned(),
                        parameters: HashMap::new(),
                    }],
                    ..Default::default()
                })
                .await
        });
        let mut client_a_reload = client_a.clone();
        let reload_task = tokio::spawn(async move {
            client_a_reload
                .repository_model_load(RepositoryModelLoadRequest {
                    model_name: "demo".to_owned(),
                    ..Default::default()
                })
                .await
        });
        let (infer_res, reload_res) = tokio::join!(infer_task, reload_task);
        assert!(infer_res.unwrap().is_ok());
        assert!(reload_res.unwrap().is_ok());

        // After reload, version 2 (scale 5.0) is active.
        let resp_v2 = client_a
            .model_infer(ModelInferRequest {
                model_name: "demo".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![1, 4],
                    ..Default::default()
                }],
                outputs: vec![InferRequestedOutputTensor {
                    name: "output".to_owned(),
                    ..Default::default()
                }],
                raw_input_contents: vec![raw_in],
                ..Default::default()
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(resp_v2.model_version, "2");
        let out_v2: Vec<f32> = resp_v2.raw_output_contents[0]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| f32::from_le_bytes(c))
            .collect();
        assert_eq!(out_v2, vec![5.0, 10.0, 15.0, 20.0]);

        // 7. Unregister shm + unload + unbind brings server back to idle.
        drop(guest_in_a);
        client_a
            .system_shared_memory_unregister(SystemSharedMemoryUnregisterRequest {
                name: String::new(),
            })
            .await
            .expect("unregister all");
        client_a
            .repository_model_unload(RepositoryModelUnloadRequest {
                model_name: "demo".to_owned(),
                ..Default::default()
            })
            .await
            .expect("unload");
    });
    server.unbind_container("aaaa1111aaaa1111");
    assert!(!server.is_idle());
    server.unbind_container("bbbb2222bbbb2222");
    assert!(server.is_idle());
    server.shutdown();
}

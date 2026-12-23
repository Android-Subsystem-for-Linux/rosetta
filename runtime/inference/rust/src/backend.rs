//! ONNX Runtime 2.0 (`ort 2.0.0-rc.15`, `load-dynamic`) inference engine and backend routing.
//!
//! `ort 2.0.0-rc.15` stores the process-wide `OrtEnv` in a `OnceLock<Weak<EnvironmentInner>>`,
//! which allows only one `EnvironmentBuilder::build()` per process lifetime. We therefore keep
//! the lightweight `OrtEnv` handle in a process-level `OnceLock`, lazily created on first model
//! load, while releasing all heavyweight `ort::session::Session` instances on unload / container
//! teardown and purging allocator pages when idle or trimmed.

use std::{
    collections::HashMap,
    ffi::c_void,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use asl_foundation::sync::MutexUnpoisonExt;
use half::{bf16, f16};
use ort::{
    environment::Environment,
    ep,
    memory::MemoryInfo,
    session::{Session, SessionInputValue, builder::GraphOptimizationLevel},
    value::{Shape, TensorRefMut, ValueType},
};
use thiserror::Error;

use crate::{
    proto::{
        TensorDType, TensorMeta, checked_tensor_byte_size, infer_model_config,
        inference::ModelConfig,
    },
    repo::{StagedModel, StagedModelPayload},
};

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("invalid inference argument: {0}")]
    InvalidArgument(String),
    #[error("inference backend unavailable: {0}")]
    Unavailable(String),
    #[error("ONNX Runtime error: {0}")]
    Runtime(String),
}

/// External vendor execution provider discovered via Android SPI (`InferenceBackendProvider`).
#[derive(Clone, Debug)]
pub struct ExternalEpSpec {
    pub id: String,
    pub ep_name: String,
    pub library_path: String,
    pub priority: i32,
    pub options: HashMap<String, String>,
}

/// Summary of runtime capabilities reported to Kotlin `InferenceControl.caps()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub ort_library_path: String,
    pub backends: Vec<String>,
}

/// Per-model backend selection parsed from `RepositoryModelLoadRequest.parameters`.
#[derive(Clone, Debug, Default)]
pub struct LoadOptions {
    pub backend: String,
    pub ep_options: HashMap<String, String>,
}

/// Input tensor view passed into [`LoadedModel::run`].
pub struct InferInput<'a> {
    pub name: &'a str,
    pub dtype: TensorDType,
    pub shape: &'a [i64],
    pub bytes: &'a [u8],
}

/// Output tensor produced by [`LoadedModel::run`].
#[derive(Clone, Debug)]
pub struct InferOutput {
    pub name: String,
    pub dtype: TensorDType,
    pub shape: Vec<i64>,
    pub bytes: Vec<u8>,
}

/// Loaded executable model held behind `Arc<dyn LoadedModel>` so unload / hot-reload never
/// invalidates an in-flight inference call.
pub trait LoadedModel: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn version(&self) -> &str;
    fn active_backend(&self) -> &str;
    fn inputs(&self) -> &[TensorMeta];
    fn outputs(&self) -> &[TensorMeta];
    fn config(&self) -> &ModelConfig;
    fn run(
        &self,
        inputs: &[InferInput<'_>],
        requested_outputs: &[String],
    ) -> Result<Vec<InferOutput>, EngineError>;
}

/// Backend engine factory creating executable [`LoadedModel`] instances from staged repo files.
pub trait InferenceEngine: Send + Sync + 'static {
    fn capabilities(&self) -> BackendCapabilities;
    fn load_model(
        &self,
        staged: StagedModel,
        options: &LoadOptions,
    ) -> Result<Arc<dyn LoadedModel>, EngineError>;
    fn trim_idle(&self);
}

static ORT_ENV: OnceLock<Environment> = OnceLock::new();
static REGISTERED_EP_LIBS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

/// Production engine backed by dynamically loaded `libonnxruntime.so` (1.32.0) via `ort`.
pub struct OrtEngine {
    ort_library_path: PathBuf,
    external_eps: Vec<ExternalEpSpec>,
}

impl OrtEngine {
    pub fn new(ort_library_path: PathBuf, mut external_eps: Vec<ExternalEpSpec>) -> Self {
        external_eps.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
        Self {
            ort_library_path,
            external_eps,
        }
    }

    fn ensure_env(&self) -> Result<&'static Environment, EngineError> {
        if let Some(env) = ORT_ENV.get() {
            self.register_external_eps(env);
            return Ok(env);
        }
        let env = ort::init_from(&self.ort_library_path)
            .map_err(|err| {
                EngineError::Unavailable(format!(
                    "load ONNX Runtime from {}: {err}",
                    self.ort_library_path.display()
                ))
            })?
            .with_name("asl-inference")
            .with_telemetry(false)
            .build()
            .map_err(|err| EngineError::Runtime(format!("create ORT environment: {err}")))?;
        let env_ref = ORT_ENV.get_or_init(|| env);
        self.register_external_eps(env_ref);
        Ok(env_ref)
    }

    fn register_external_eps(&self, env: &Environment) {
        let registered = REGISTERED_EP_LIBS.get_or_init(|| Mutex::new(Vec::new()));
        let mut guard = registered.lock_unpoison();
        for spec in &self.external_eps {
            if guard.iter().any(|id| id == &spec.id) {
                continue;
            }
            match env.register_ep_library(&spec.id, &spec.library_path) {
                Ok(()) => {
                    log::info!(
                        "registered external EP library {} ({}) from {}",
                        spec.id,
                        spec.ep_name,
                        spec.library_path
                    );
                    guard.push(spec.id.clone());
                }
                Err(err) => {
                    log::warn!(
                        "failed to register external EP library {} from {}: {err}",
                        spec.id,
                        spec.library_path
                    );
                }
            }
        }
    }

    fn build_session(
        &self,
        env: &Environment,
        payload: &StagedModelPayload,
        options: &LoadOptions,
    ) -> Result<(Session, String), EngineError> {
        let pref = options.backend.trim().to_ascii_lowercase();
        let pref = if pref.is_empty() {
            "auto"
        } else {
            pref.as_str()
        };

        match pref {
            "cpu" | "xnnpack" => {
                let session = self.commit_with_cpu_xnnpack(env, payload)?;
                Ok((session, "BACKEND_CPU".to_owned()))
            }
            "nnapi" => {
                let session = self.commit_with_nnapi(env, payload, options)?;
                Ok((session, "BACKEND_NNAPI".to_owned()))
            }
            "auto" => {
                for ep in &self.external_eps {
                    match self.commit_with_external_ep(env, payload, ep, options) {
                        Ok(session) => {
                            return Ok((
                                session,
                                format!("BACKEND_{}", ep.id.to_ascii_uppercase()),
                            ));
                        }
                        Err(err) => {
                            log::warn!(
                                "external EP {} failed during session creation, falling back: {err}",
                                ep.id
                            );
                        }
                    }
                }
                #[cfg(target_os = "android")]
                match self.commit_with_nnapi(env, payload, options) {
                    Ok(session) => return Ok((session, "BACKEND_NNAPI".to_owned())),
                    Err(err) => {
                        log::warn!(
                            "NNAPI EP unavailable/failed, falling back to CPU/XNNPACK: {err}"
                        );
                    }
                }
                let session = self.commit_with_cpu_xnnpack(env, payload)?;
                Ok((session, "BACKEND_CPU".to_owned()))
            }
            other => {
                let ep = self
                    .external_eps
                    .iter()
                    .find(|e| e.id.eq_ignore_ascii_case(other))
                    .ok_or_else(|| {
                        EngineError::InvalidArgument(format!(
                            "unknown backend preference {other:?}"
                        ))
                    })?;
                let session = self.commit_with_external_ep(env, payload, ep, options)?;
                Ok((session, format!("BACKEND_{}", ep.id.to_ascii_uppercase())))
            }
        }
    }

    fn commit_with_external_ep(
        &self,
        env: &Environment,
        payload: &StagedModelPayload,
        ep_spec: &ExternalEpSpec,
        options: &LoadOptions,
    ) -> Result<Session, EngineError> {
        let mut merged_opts = ep_spec.options.clone();
        merged_opts.extend(options.ep_options.clone());

        let matched: Vec<_> = env
            .devices()
            .filter(|dev| {
                dev.ep()
                    .is_ok_and(|name| name.eq_ignore_ascii_case(&ep_spec.ep_name))
            })
            .collect();
        if matched.is_empty() {
            return Err(EngineError::Unavailable(format!(
                "no ORT devices advertised for EP {}",
                ep_spec.ep_name
            )));
        }

        let mut builder = Session::builder(env)
            .map_err(|err| EngineError::Runtime(format!("Session::builder: {err}")))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|err| EngineError::Runtime(format!("with_optimization_level: {err}")))?;

        let opt_pairs: Vec<(String, String)> = merged_opts.into_iter().collect();
        builder = builder
            .with_devices(
                matched,
                if opt_pairs.is_empty() {
                    None
                } else {
                    Some(opt_pairs.as_slice())
                },
            )
            .map_err(|err| {
                EngineError::Runtime(format!("with_devices({}): {err}", ep_spec.ep_name))
            })?;

        commit_payload(&mut builder, payload)
    }

    fn commit_with_nnapi(
        &self,
        env: &Environment,
        payload: &StagedModelPayload,
        options: &LoadOptions,
    ) -> Result<Session, EngineError> {
        let use_fp16 = options
            .ep_options
            .get("nnapi_use_fp16")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let nnapi = ep::NNAPI::default()
            .with_disable_cpu(true)
            .with_fp16(use_fp16)
            .build()
            .error_on_failure();
        let mut builder = Session::builder(env)
            .map_err(|err| EngineError::Runtime(format!("Session::builder: {err}")))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|err| EngineError::Runtime(format!("with_optimization_level: {err}")))?
            .with_execution_providers([nnapi])
            .map_err(|err| EngineError::Unavailable(format!("NNAPI EP failed: {err}")))?;
        commit_payload(&mut builder, payload)
    }

    fn commit_with_cpu_xnnpack(
        &self,
        env: &Environment,
        payload: &StagedModelPayload,
    ) -> Result<Session, EngineError> {
        let mut builder = Session::builder(env)
            .map_err(|err| EngineError::Runtime(format!("Session::builder: {err}")))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|err| EngineError::Runtime(format!("with_optimization_level: {err}")))?
            .with_execution_providers([ep::XNNPACK::default().build(), ep::CPU::default().build()])
            .map_err(|err| EngineError::Runtime(format!("CPU/XNNPACK EP failed: {err}")))?;
        commit_payload(&mut builder, payload)
    }
}

fn commit_payload(
    builder: &mut ort::session::builder::SessionBuilder,
    payload: &StagedModelPayload,
) -> Result<Session, EngineError> {
    match payload {
        StagedModelPayload::InMemory(bytes) => builder
            .commit_from_memory(bytes)
            .map_err(|err| EngineError::Runtime(format!("commit_from_memory: {err}"))),
        StagedModelPayload::StagedDir { model_file, .. } => builder
            .commit_from_file(model_file)
            .map_err(|err| EngineError::Runtime(format!("commit_from_file: {err}"))),
    }
}

impl InferenceEngine for OrtEngine {
    fn capabilities(&self) -> BackendCapabilities {
        let mut backends: Vec<String> = self
            .external_eps
            .iter()
            .map(|ep| format!("BACKEND_{}", ep.id.to_ascii_uppercase()))
            .collect();
        #[cfg(target_os = "android")]
        backends.push("BACKEND_NNAPI".to_owned());
        backends.push("BACKEND_CPU".to_owned());
        BackendCapabilities {
            ort_library_path: self.ort_library_path.to_string_lossy().into_owned(),
            backends,
        }
    }

    fn load_model(
        &self,
        staged: StagedModel,
        options: &LoadOptions,
    ) -> Result<Arc<dyn LoadedModel>, EngineError> {
        let env = self.ensure_env()?;
        let (session, active_backend) = self.build_session(env, &staged.payload, options)?;
        // `staged.payload` drops at the end of this function, removing any temporary staging dir.
        let inputs = extract_outlet_meta(session.inputs())?;
        let outputs = extract_outlet_meta(session.outputs())?;
        let mut config = staged
            .config
            .unwrap_or_else(|| infer_model_config(&staged.name, &inputs, &outputs));
        if config.name.is_empty() {
            config.name.clone_from(&staged.name);
        }
        if config.platform.is_empty() {
            config.platform = "onnxruntime_onnx".to_owned();
        }
        Ok(Arc::new(OrtLoadedModel {
            name: staged.name,
            version: staged.version,
            active_backend,
            inputs,
            outputs,
            config,
            session: Mutex::new(session),
        }))
    }

    fn trim_idle(&self) {
        purge_allocator_memory();
    }
}

fn extract_outlet_meta(outlets: &[ort::value::Outlet]) -> Result<Vec<TensorMeta>, EngineError> {
    let mut metas = Vec::with_capacity(outlets.len());
    for outlet in outlets {
        match outlet.dtype() {
            ValueType::Tensor { ty, shape, .. } => {
                let dtype = TensorDType::from_ort(*ty).ok_or_else(|| {
                    EngineError::Runtime(format!(
                        "unsupported tensor element type {ty:?} on outlet {:?}",
                        outlet.name()
                    ))
                })?;
                metas.push(TensorMeta {
                    name: outlet.name().to_owned(),
                    dtype,
                    shape: shape.iter().copied().collect(),
                });
            }
            other => {
                return Err(EngineError::Runtime(format!(
                    "unsupported non-tensor outlet {:?}: {other:?}",
                    outlet.name()
                )));
            }
        }
    }
    Ok(metas)
}

struct OrtLoadedModel {
    name: String,
    version: String,
    active_backend: String,
    inputs: Vec<TensorMeta>,
    outputs: Vec<TensorMeta>,
    config: ModelConfig,
    session: Mutex<Session>,
}

/// Zero-copy view when `bytes` meets `align`, falling back to an aligned copy only for
/// unaligned client buffers (or invalid bool byte sanitization).
enum AlignedBytes<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u64>),
}

impl<'a> AlignedBytes<'a> {
    fn for_input(dtype: TensorDType, bytes: &'a [u8]) -> Result<Self, EngineError> {
        if dtype == TensorDType::Bool && bytes.iter().any(|&b| b > 1) {
            return Err(EngineError::InvalidArgument(
                "BOOL tensor bytes must be 0 or 1".to_owned(),
            ));
        }
        let align = dtype.elem_align();
        if (bytes.as_ptr() as usize).is_multiple_of(align) {
            return Ok(Self::Borrowed(bytes));
        }
        let words = bytes.len().div_ceil(std::mem::size_of::<u64>());
        let mut storage = vec![0u64; words];
        // SAFETY: `storage` holds `words * 8 >= bytes.len()` initialized writable bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                storage.as_mut_ptr().cast::<u8>(),
                bytes.len(),
            );
        }
        Ok(Self::Owned(storage))
    }

    fn as_ptr(&self) -> *const u8 {
        match self {
            Self::Borrowed(slice) => slice.as_ptr(),
            Self::Owned(buf) => buf.as_ptr().cast::<u8>(),
        }
    }
}

fn build_input_value<'a>(
    dtype: TensorDType,
    shape: &[i64],
    aligned: &'a AlignedBytes<'a>,
) -> Result<SessionInputValue<'a>, EngineError> {
    let ort_shape = Shape::from(shape);
    let mem_info = MemoryInfo::default();
    let ptr = aligned.as_ptr().cast_mut().cast::<c_void>();

    macro_rules! make_tensor {
        ($ty:ty) => {{
            // SAFETY: `aligned` lives for `'a`, its byte length matches `shape * size_of::<$ty>()`
            // (validated before calling `run`), its pointer is aligned to `align_of::<$ty>()`,
            // and ONNX Runtime only reads input tensor buffers during `Session::run`.
            let tensor = unsafe { TensorRefMut::<$ty>::from_raw(mem_info, ptr, ort_shape) }
                .map_err(|err| EngineError::Runtime(format!("create input tensor: {err}")))?;
            Ok(SessionInputValue::from(tensor))
        }};
    }

    match dtype {
        TensorDType::Bool => make_tensor!(bool),
        TensorDType::Uint8 => make_tensor!(u8),
        TensorDType::Uint16 => make_tensor!(u16),
        TensorDType::Uint32 => make_tensor!(u32),
        TensorDType::Uint64 => make_tensor!(u64),
        TensorDType::Int8 => make_tensor!(i8),
        TensorDType::Int16 => make_tensor!(i16),
        TensorDType::Int32 => make_tensor!(i32),
        TensorDType::Int64 => make_tensor!(i64),
        TensorDType::Fp16 => make_tensor!(f16),
        TensorDType::Bf16 => make_tensor!(bf16),
        TensorDType::Fp32 => make_tensor!(f32),
        TensorDType::Fp64 => make_tensor!(f64),
    }
}

fn extract_output_value(
    name: &str,
    val: &ort::value::DynValue,
) -> Result<InferOutput, EngineError> {
    let ty = val.dtype().tensor_type().ok_or_else(|| {
        EngineError::Runtime(format!("output tensor {name:?} is not a dense tensor"))
    })?;
    let dtype = TensorDType::from_ort(ty).ok_or_else(|| {
        EngineError::Runtime(format!("unsupported output dtype {ty:?} on {name:?}"))
    })?;

    macro_rules! extract_bytes {
        ($rust_ty:ty) => {{
            let (shape, slice) = val
                .try_extract_tensor::<$rust_ty>()
                .map_err(|err| EngineError::Runtime(format!("extract output {name:?}: {err}")))?;
            let shape_vec: Vec<i64> = shape.iter().copied().collect();
            let byte_len = std::mem::size_of_val(slice);
            // SAFETY: `$rust_ty` is a packed primitive / f16 / bf16 / bool value with no padding
            // bytes, and `slice` is valid for `byte_len` contiguous initialized bytes.
            let raw = unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), byte_len) };
            Ok(InferOutput {
                name: name.to_owned(),
                dtype,
                shape: shape_vec,
                bytes: raw.to_vec(),
            })
        }};
    }

    match dtype {
        TensorDType::Bool => extract_bytes!(bool),
        TensorDType::Uint8 => extract_bytes!(u8),
        TensorDType::Uint16 => extract_bytes!(u16),
        TensorDType::Uint32 => extract_bytes!(u32),
        TensorDType::Uint64 => extract_bytes!(u64),
        TensorDType::Int8 => extract_bytes!(i8),
        TensorDType::Int16 => extract_bytes!(i16),
        TensorDType::Int32 => extract_bytes!(i32),
        TensorDType::Int64 => extract_bytes!(i64),
        TensorDType::Fp16 => extract_bytes!(f16),
        TensorDType::Bf16 => extract_bytes!(bf16),
        TensorDType::Fp32 => extract_bytes!(f32),
        TensorDType::Fp64 => extract_bytes!(f64),
    }
}

impl LoadedModel for OrtLoadedModel {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn active_backend(&self) -> &str {
        &self.active_backend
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
        let mut aligned_buffers = Vec::with_capacity(inputs.len());
        for input in inputs {
            let expected = checked_tensor_byte_size(input.dtype, input.shape)
                .map_err(EngineError::InvalidArgument)?;
            if input.bytes.len() != expected {
                return Err(EngineError::InvalidArgument(format!(
                    "input {:?} byte length {} != expected {}",
                    input.name,
                    input.bytes.len(),
                    expected
                )));
            }
            aligned_buffers.push(AlignedBytes::for_input(input.dtype, input.bytes)?);
        }

        let mut ort_inputs: Vec<(String, SessionInputValue<'_>)> = Vec::with_capacity(inputs.len());
        for (input, aligned) in inputs.iter().zip(&aligned_buffers) {
            let value = build_input_value(input.dtype, input.shape, aligned)?;
            ort_inputs.push((input.name.to_owned(), value));
        }

        let mut session = self.session.lock_unpoison();
        let ort_outputs = session
            .run(ort_inputs)
            .map_err(|err| EngineError::Runtime(format!("ORT session.run failed: {err}")))?;

        let mut results = Vec::with_capacity(requested_outputs.len());
        for out_name in requested_outputs {
            let val = ort_outputs.get(out_name.as_str()).ok_or_else(|| {
                EngineError::InvalidArgument(format!(
                    "requested output {out_name:?} not produced by model {:?}",
                    self.name
                ))
            })?;
            results.push(extract_output_value(out_name, val)?);
        }
        Ok(results)
    }
}

fn purge_allocator_memory() {
    #[cfg(target_os = "android")]
    {
        // Android bionic Scudo/jemalloc M_PURGE (-101): aggressively return freed pages to OS.
        const ANDROID_M_PURGE: libc::c_int = -101;
        // SAFETY: `dlsym(RTLD_DEFAULT, "mallopt")` resolves bionic's `int mallopt(int, int)`
        // (present since API 26); calling it with `M_PURGE` is a thread-safe advisory hint.
        unsafe {
            let sym = libc::dlsym(libc::RTLD_DEFAULT, c"mallopt".as_ptr());
            if !sym.is_null() {
                let mallopt: extern "C" fn(libc::c_int, libc::c_int) -> libc::c_int =
                    std::mem::transmute(sym);
                let _ = mallopt(ANDROID_M_PURGE, 0);
            }
        }
    }
}

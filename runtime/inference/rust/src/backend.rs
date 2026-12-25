//! ONNX Runtime 2.0 (`ort 2.0.0-rc.15`, `load-dynamic`) inference engine and backend routing.
//!
//! `ort 2.0.0-rc.15` stores the process-wide `OrtEnv` in a `OnceLock<Weak<EnvironmentInner>>`,
//! which allows only one `EnvironmentBuilder::build()` per process lifetime. We therefore keep
//! the lightweight `OrtEnv` handle in a process-level `OnceLock`, lazily created on first model
//! load, while releasing all heavyweight `ort::session::Session` instances on unload / container
//! teardown and purging allocator pages when idle or trimmed.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use asl_foundation::sync::MutexUnpoisonExt;
use ort::{
    environment::Environment,
    ep,
    session::{Session, SessionInputValue, builder::GraphOptimizationLevel},
    value::ValueType,
};
use thiserror::Error;

use crate::{
    ep_cache::{commit_with_external_ep, probe_external_ep},
    proto::{
        TensorDType, TensorMeta, checked_tensor_byte_size, infer_model_config,
        inference::{ModelConfig, model_instance_group},
    },
    repo::{StagedModel, StagedModelPayload},
    tensor::{AlignedBytes, build_input_value, extract_output_value},
};

pub use crate::tensor::{InferInput, InferOutput, InputData};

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
    pub ep_context_cache_dir: Option<PathBuf>,
}

impl ExternalEpSpec {
    pub(crate) fn backend_label(&self) -> String {
        format!("BACKEND_{}", self.id.to_ascii_uppercase())
    }
}

/// Summary of runtime capabilities reported via `NativeInferenceServer::capabilities()`.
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
static ORT_ENV_INIT_MU: Mutex<()> = Mutex::new(());
static REGISTERED_EP_STATES: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

/// Resolves the effective backend preference from explicit RPC load parameters first, then
/// `config.pbtxt` `parameters["backend"]` or all-`KIND_CPU` `instance_group`, defaulting to `auto`.
pub(crate) fn resolve_backend_preference(
    options: &LoadOptions,
    config: Option<&ModelConfig>,
) -> String {
    let explicit = options.backend.trim();
    if !explicit.is_empty() {
        return explicit.to_ascii_lowercase();
    }
    if let Some(cfg) = config {
        if let Some(param) = cfg
            .parameters
            .get("backend")
            .or_else(|| cfg.parameters.get("provider"))
        {
            let trimmed = param.string_value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_ascii_lowercase();
            }
        }
        if !cfg.instance_group.is_empty()
            && cfg
                .instance_group
                .iter()
                .all(|g| g.kind == model_instance_group::Kind::Cpu as i32)
        {
            return "cpu".to_owned();
        }
    }
    "auto".to_owned()
}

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
        let _init_guard = ORT_ENV_INIT_MU.lock_unpoison();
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
        let states = REGISTERED_EP_STATES.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = states.lock_unpoison();
        for spec in &self.external_eps {
            if guard.contains_key(&spec.id) {
                continue;
            }
            // Pass `spec.ep_name` as the ORT registration name: plugin EPs such as Qualcomm QNN
            // (`CreateEpFactories(registration_name, ...)`) forward it verbatim as their
            // `OrtEpDevice` EP name, which must match `SessionBuilder::with_devices` prefixes.
            match env.register_ep_library(&spec.ep_name, &spec.library_path) {
                Ok(()) => {
                    let devices: Vec<String> = env
                        .devices()
                        .filter(|dev| {
                            dev.ep()
                                .is_ok_and(|name| name.eq_ignore_ascii_case(&spec.ep_name))
                        })
                        .map(|dev| {
                            let hw = dev.hardware_device();
                            format!("{:?}:{}", hw.ty(), hw.vendor().unwrap_or("unknown"))
                        })
                        .collect();
                    let available = if devices.is_empty() {
                        log::info!(
                            "registered external EP library {} ({}) from {}; devices=[] (disabled)",
                            spec.id,
                            spec.ep_name,
                            spec.library_path
                        );
                        false
                    } else {
                        match probe_external_ep(env, spec) {
                            Ok(()) => {
                                log::info!(
                                    "registered external EP library {} ({}) from {}; devices={devices:?} (probe OK)",
                                    spec.id,
                                    spec.ep_name,
                                    spec.library_path
                                );
                                true
                            }
                            Err(err) => {
                                log::warn!(
                                    "external EP {} ({}) advertised devices={devices:?} but failed hardware probe ({err}); disabling and falling back",
                                    spec.id,
                                    spec.ep_name
                                );
                                false
                            }
                        }
                    };
                    guard.insert(spec.id.clone(), available);
                }
                Err(err) => {
                    guard.insert(spec.id.clone(), false);
                    log::warn!(
                        "failed to register external EP library {} ({}) from {}: {err}",
                        spec.id,
                        spec.ep_name,
                        spec.library_path
                    );
                }
            }
        }
    }

    fn is_external_ep_available(id: &str) -> bool {
        let states = REGISTERED_EP_STATES.get_or_init(|| Mutex::new(HashMap::new()));
        states.lock_unpoison().get(id).copied().unwrap_or(false)
    }

    fn build_session(
        &self,
        env: &Environment,
        payload: &StagedModelPayload,
        config: Option<&ModelConfig>,
        options: &LoadOptions,
    ) -> Result<(Session, String), EngineError> {
        let pref = resolve_backend_preference(options, config);

        match pref.as_str() {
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
                    if !Self::is_external_ep_available(&ep.id) {
                        continue;
                    }
                    match commit_with_external_ep(env, payload, ep, options) {
                        Ok(session) => {
                            return Ok((session, ep.backend_label()));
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
                if !Self::is_external_ep_available(&ep.id) {
                    return Err(EngineError::Unavailable(format!(
                        "external EP {} ({}) is unavailable on this device",
                        ep.id, ep.ep_name
                    )));
                }
                let session = commit_with_external_ep(env, payload, ep, options)?;
                Ok((session, ep.backend_label()))
            }
        }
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

pub(crate) fn commit_payload(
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
        let states = REGISTERED_EP_STATES.get_or_init(|| Mutex::new(HashMap::new()));
        let guard = states.lock_unpoison();
        let mut backends: Vec<String> = self
            .external_eps
            .iter()
            .filter(|ep| guard.get(&ep.id).copied().unwrap_or(true))
            .map(ExternalEpSpec::backend_label)
            .collect();
        drop(guard);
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
        let (session, active_backend) =
            self.build_session(env, &staged.payload, staged.config.as_ref(), options)?;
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
            if input.data.len() != expected {
                return Err(EngineError::InvalidArgument(format!(
                    "input {:?} byte length {} != expected {}",
                    input.name,
                    input.data.len(),
                    expected
                )));
            }
            aligned_buffers.push(AlignedBytes::for_input(input.dtype, &input.data)?);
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

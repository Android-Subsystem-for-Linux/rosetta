//! ONNX Runtime 2.0 (`ort 2.0.0-rc.15`, `load-dynamic`) inference engine and backend routing.
//!
//! `ort 2.0.0-rc.15` stores the process-wide `OrtEnv` in a `OnceLock<Weak<EnvironmentInner>>`,
//! which allows only one `EnvironmentBuilder::build()` per process lifetime. We therefore keep
//! the lightweight `OrtEnv` handle in a process-level `OnceLock`, lazily created on first model
//! load, while releasing all heavyweight `ort::session::Session` instances on unload / container
//! teardown and purging allocator pages when idle or trimmed.

use std::{
    collections::HashMap,
    ffi::CString,
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
};

use asl_foundation::sync::MutexUnpoisonExt;
use ort::{
    AsPointer,
    environment::Environment,
    ep,
    memory::MemoryInfo,
    session::{
        IoBinding, Session, SessionInputValue, SessionOutputs, builder::GraphOptimizationLevel,
    },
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
    shm::ShmRegion,
    tensor::{
        AlignedBytes, build_input_value, build_output_value, extract_output_tensor_meta,
        extract_output_value, output_tensor_data_ptr, write_output_value_to_shm,
    },
};

pub use crate::tensor::{
    InferInput, InferOutput, InferOutputRequest, InputData, OutputData, OutputTarget,
};

pub(crate) const MAX_SESSION_INSTANCES: usize = 64;
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_M_PURGE: i32 = -101;
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_M_PURGE_ALL: i32 = -104;

#[cfg(target_os = "android")]
const _: () = {
    assert!(ANDROID_M_PURGE == ndk_sys::M_PURGE);
    assert!(ANDROID_M_PURGE_ALL == ndk_sys::M_PURGE_ALL);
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
    pub ep_context_cache_dir: Option<PathBuf>,
}

impl ExternalEpSpec {
    pub(crate) fn backend_label(&self) -> String {
        format!("BACKEND_{}", self.id.to_ascii_uppercase())
    }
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
        requested_outputs: &[InferOutputRequest<'_>],
    ) -> Result<Vec<InferOutput>, EngineError>;
}

/// Backend engine factory creating executable [`LoadedModel`] instances from staged repo files.
pub trait InferenceEngine: Send + Sync + 'static {
    fn load_model(
        &self,
        staged: StagedModel,
        options: &LoadOptions,
    ) -> Result<Arc<dyn LoadedModel>, EngineError>;
    fn trim_idle(&self);
}

/// Thread-safe checkout pool of independent `T` instances (`Session`s) enabling true parallel
/// inference when `instance_group.count > 1` without ever calling `Session::run(&mut self)`
/// concurrently on the same instance.
pub(crate) struct SessionPool<T> {
    available: Mutex<Vec<T>>,
    cvar: Condvar,
    #[cfg(test)]
    capacity: usize,
}

impl<T> SessionPool<T> {
    pub(crate) fn new(items: Vec<T>) -> Self {
        assert!(
            !items.is_empty(),
            "SessionPool requires at least one instance"
        );
        #[cfg(test)]
        let capacity = items.len();
        Self {
            available: Mutex::new(items),
            cvar: Condvar::new(),
            #[cfg(test)]
            capacity,
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn checkout(&self) -> SessionLease<'_, T> {
        let mut guard = self.available.lock_unpoison();
        loop {
            if let Some(item) = guard.pop() {
                return SessionLease {
                    pool: self,
                    item: Some(item),
                };
            }
            guard = self
                .cvar
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Exclusive RAII lease checked out from [`SessionPool`], always returned on drop (including unwind).
pub(crate) struct SessionLease<'a, T> {
    pool: &'a SessionPool<T>,
    item: Option<T>,
}

impl<T> Deref for SessionLease<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.item
            .as_ref()
            .expect("SessionLease holds an active item")
    }
}

impl<T> DerefMut for SessionLease<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.item
            .as_mut()
            .expect("SessionLease holds an active item")
    }
}

impl<T> Drop for SessionLease<'_, T> {
    fn drop(&mut self) {
        if let Some(item) = self.item.take() {
            self.pool.available.lock_unpoison().push(item);
            self.pool.cvar.notify_one();
        }
    }
}

/// Per-output execution binding strategy decided from model metadata and `/dev/shm` alignment.
pub(crate) enum OutputPlan<'a> {
    Raw,
    /// Static positive output shape + element-aligned `/dev/shm` pointer + sufficient capacity:
    /// bound straight to `/dev/shm` via `IoBinding::bind_output` (0 copies).
    ShmZeroCopy {
        region: &'a ShmRegion,
        offset: u64,
        byte_size: usize,
        ptr: *mut u8,
        expected_bytes: usize,
    },
    /// Dynamic output shape or unaligned `/dev/shm` offset: bound to host CPU via
    /// `IoBinding::bind_output_to_device` and copied directly into `region.write_disjoint` (1 copy,
    /// no intermediate `Vec<u8>`).
    ShmDirectCopy {
        region: &'a ShmRegion,
        offset: u64,
        byte_size: usize,
    },
}

pub(crate) struct PlannedOutput<'a> {
    pub(crate) name: &'a str,
    pub(crate) meta: &'a TensorMeta,
    pub(crate) plan: OutputPlan<'a>,
}

/// Validates requested outputs against `model_outputs` and classifies each output as raw,
/// zero-copy shm `IoBinding::bind_output`, or single-copy shm direct-write fallback.
///
/// # Safety
/// Every `OutputTarget::Shm` span in `requested_outputs` must be disjoint from every input span
/// and every other output span on the same backing `/dev/shm` object (enforced by
/// `validate_no_shm_overlap`), and every backing `ShmRegion` must outlive the returned plan.
pub(crate) unsafe fn plan_requested_outputs<'a>(
    model_name: &str,
    model_outputs: &'a [TensorMeta],
    requested_outputs: &'a [InferOutputRequest<'a>],
) -> Result<Vec<PlannedOutput<'a>>, EngineError> {
    let mut planned: Vec<PlannedOutput<'a>> = Vec::with_capacity(requested_outputs.len());
    for req in requested_outputs {
        if planned.iter().any(|existing| existing.name == req.name) {
            return Err(EngineError::InvalidArgument(format!(
                "duplicate requested output {:?}",
                req.name
            )));
        }
        let meta = model_outputs
            .iter()
            .find(|m| m.name == req.name)
            .ok_or_else(|| {
                EngineError::InvalidArgument(format!(
                    "requested output {:?} not produced by model {model_name:?}",
                    req.name
                ))
            })?;

        let plan = match &req.target {
            OutputTarget::Raw => OutputPlan::Raw,
            OutputTarget::Shm {
                region,
                offset,
                byte_size,
            } => {
                if meta.shape.iter().all(|&d| d > 0) {
                    let expected_bytes = checked_tensor_byte_size(meta.dtype, &meta.shape)
                        .map_err(EngineError::InvalidArgument)?;
                    if expected_bytes > *byte_size {
                        return Err(EngineError::InvalidArgument(format!(
                            "output {:?} requires {expected_bytes} bytes exceeding shared_memory_byte_size {byte_size}",
                            meta.name
                        )));
                    }
                    // SAFETY: Disjointness and lifetime of `region` are guaranteed by the caller.
                    let ptr = unsafe { region.mut_ptr_at(*offset, expected_bytes) }
                        .map_err(|err| EngineError::InvalidArgument(err.to_string()))?;
                    if (ptr as usize).is_multiple_of(meta.dtype.elem_align()) {
                        OutputPlan::ShmZeroCopy {
                            region,
                            offset: *offset,
                            byte_size: *byte_size,
                            ptr,
                            expected_bytes,
                        }
                    } else {
                        OutputPlan::ShmDirectCopy {
                            region,
                            offset: *offset,
                            byte_size: *byte_size,
                        }
                    }
                } else {
                    OutputPlan::ShmDirectCopy {
                        region,
                        offset: *offset,
                        byte_size: *byte_size,
                    }
                }
            }
        };

        planned.push(PlannedOutput {
            name: req.name,
            meta,
            plan,
        });
    }
    Ok(planned)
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

/// Resolves total concurrent `Session` instance count from Triton `config.pbtxt` `instance_group`.
///
/// Defaults to `1` when omitted or empty (identical memory footprint to single-session mode);
/// each `instance_group` entry with proto3-default `count == 0` counts as `1`; negative counts or
/// totals above [`MAX_SESSION_INSTANCES`] are rejected.
pub(crate) fn resolve_instance_count(config: Option<&ModelConfig>) -> Result<usize, EngineError> {
    let Some(cfg) = config else {
        return Ok(1);
    };
    if cfg.instance_group.is_empty() {
        return Ok(1);
    }
    let mut total = 0usize;
    for group in &cfg.instance_group {
        if group.count < 0 {
            return Err(EngineError::InvalidArgument(format!(
                "instance_group count must be non-negative, got {}",
                group.count
            )));
        }
        let group_count = if group.count == 0 {
            1usize
        } else {
            group.count as usize
        };
        total = total.checked_add(group_count).ok_or_else(|| {
            EngineError::InvalidArgument("instance_group total count overflow".to_owned())
        })?;
    }
    if total > MAX_SESSION_INSTANCES {
        return Err(EngineError::InvalidArgument(format!(
            "instance_group total count {total} exceeds maximum {MAX_SESSION_INSTANCES}"
        )));
    }
    Ok(total.max(1))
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

    fn build_session_for_pref(
        &self,
        env: &Environment,
        payload: &StagedModelPayload,
        pref: &str,
        options: &LoadOptions,
    ) -> Result<(Session, String, String), EngineError> {
        match pref {
            "cpu" | "xnnpack" => {
                let session = self.commit_with_cpu_xnnpack(env, payload)?;
                Ok((session, "BACKEND_CPU".to_owned(), "cpu".to_owned()))
            }
            "nnapi" => {
                let session = self.commit_with_nnapi(env, payload, options)?;
                Ok((session, "BACKEND_NNAPI".to_owned(), "nnapi".to_owned()))
            }
            "auto" => {
                for ep in &self.external_eps {
                    if !Self::is_external_ep_available(&ep.id) {
                        continue;
                    }
                    match commit_with_external_ep(env, payload, ep, options) {
                        Ok(session) => {
                            return Ok((session, ep.backend_label(), ep.id.clone()));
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
                    Ok(session) => {
                        return Ok((session, "BACKEND_NNAPI".to_owned(), "nnapi".to_owned()));
                    }
                    Err(err) => {
                        log::warn!(
                            "NNAPI EP unavailable/failed, falling back to CPU/XNNPACK: {err}"
                        );
                    }
                }
                let session = self.commit_with_cpu_xnnpack(env, payload)?;
                Ok((session, "BACKEND_CPU".to_owned(), "cpu".to_owned()))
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
                Ok((session, ep.backend_label(), ep.id.clone()))
            }
        }
    }

    fn build_sessions(
        &self,
        env: &Environment,
        payload: &StagedModelPayload,
        config: Option<&ModelConfig>,
        options: &LoadOptions,
        instance_count: usize,
    ) -> Result<(Vec<Session>, String), EngineError> {
        let pref = resolve_backend_preference(options, config);
        let (first, active_backend, resolved_pref) =
            self.build_session_for_pref(env, payload, &pref, options)?;
        let mut sessions = Vec::with_capacity(instance_count);
        sessions.push(first);
        for _ in 1..instance_count {
            let (session, _, _) =
                self.build_session_for_pref(env, payload, &resolved_pref, options)?;
            sessions.push(session);
        }
        Ok((sessions, active_backend))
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
    fn load_model(
        &self,
        staged: StagedModel,
        options: &LoadOptions,
    ) -> Result<Arc<dyn LoadedModel>, EngineError> {
        let instance_count = resolve_instance_count(staged.config.as_ref())?;
        let env = self.ensure_env()?;
        let (sessions, active_backend) = self.build_sessions(
            env,
            &staged.payload,
            staged.config.as_ref(),
            options,
            instance_count,
        )?;
        // `staged.payload` drops at the end of this function, removing any temporary staging dir.
        let inputs = extract_outlet_meta(sessions[0].inputs())?;
        let outputs = extract_outlet_meta(sessions[0].outputs())?;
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
            sessions: SessionPool::new(sessions),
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
    sessions: SessionPool<Session>,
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
        requested_outputs: &[InferOutputRequest<'_>],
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

        // SAFETY: `infer.rs` enforces `validate_no_shm_overlap` before invoking `run` and keeps
        // every backing `Arc<ShmRegion>` alive until after `run` returns.
        let planned =
            unsafe { plan_requested_outputs(&self.name, &self.outputs, requested_outputs) }?;
        if planned.is_empty() {
            return Ok(Vec::new());
        }

        let mut ort_inputs: Vec<(String, SessionInputValue<'_>)> = Vec::with_capacity(inputs.len());
        for (input, aligned) in inputs.iter().zip(&aligned_buffers) {
            let value = build_input_value(input.dtype, input.shape, aligned)?;
            ort_inputs.push((input.name.to_owned(), value));
        }

        let has_shm_output = planned.iter().any(|p| !matches!(p.plan, OutputPlan::Raw));
        let mut session = self.sessions.checkout();

        if has_shm_output {
            // Nested block guarantees `ort_outputs` and `binding` drop strictly BEFORE
            // `ort_inputs`, `aligned_buffers`, and caller-owned `Arc<ShmRegion>`s.
            let cpu_mem = MemoryInfo::default();
            let mut binding = session
                .create_binding()
                .map_err(|err| EngineError::Runtime(format!("Session::create_binding: {err}")))?;
            for (name, value) in &ort_inputs {
                // SAFETY: `binding` drops at the end of this block before `ort_inputs`,
                // `aligned_buffers`, and any input `ShmRegion`.
                unsafe { bind_input_borrowed(&mut binding, name, value) }?;
            }
            for item in &planned {
                match item.plan {
                    OutputPlan::ShmZeroCopy { ptr, .. } => {
                        // SAFETY: `ptr` is aligned to `item.meta.dtype.elem_align()`, in-bounds
                        // for `expected_bytes` inside a shrink-sealed `MmapRaw` kept alive across
                        // `run`, and disjoint from all other inputs/outputs; `binding` drops
                        // before `run` returns.
                        let out_val =
                            unsafe { build_output_value(item.meta.dtype, &item.meta.shape, ptr) }?;
                        binding.bind_output(item.name, out_val).map_err(|err| {
                            EngineError::Runtime(format!(
                                "IoBinding::bind_output({:?}): {err}",
                                item.name
                            ))
                        })?;
                    }
                    OutputPlan::ShmDirectCopy { .. } | OutputPlan::Raw => {
                        binding
                            .bind_output_to_device(item.name, &cpu_mem)
                            .map_err(|err| {
                                EngineError::Runtime(format!(
                                    "IoBinding::bind_output_to_device({:?}): {err}",
                                    item.name
                                ))
                            })?;
                    }
                }
            }

            let ort_outputs = session.run_binding(&binding).map_err(|err| {
                EngineError::Runtime(format!("ORT session.run_binding failed: {err}"))
            })?;
            binding.synchronize_outputs().map_err(|err| {
                EngineError::Runtime(format!("IoBinding::synchronize_outputs failed: {err}"))
            })?;
            // SAFETY: Disjointness of every `ShmRegion` span was verified by caller before `run`.
            unsafe { finalize_ort_outputs(&self.name, &planned, &ort_outputs) }
        } else {
            let ort_outputs = session
                .run(ort_inputs)
                .map_err(|err| EngineError::Runtime(format!("ORT session.run failed: {err}")))?;
            // SAFETY: All planned outputs are `OutputPlan::Raw`.
            unsafe { finalize_ort_outputs(&self.name, &planned, &ort_outputs) }
        }
    }
}

/// Binds a borrowed `SessionInputValue` directly via `OrtApi::BindInput`, avoiding
/// `ort::session::IoBinding::bind_input`'s forced `DynTensor::clone()` (which runs an internal
/// `Identity` session and copies every non-upgradable CPU tensor).
///
/// # Safety
/// `value` and its backing memory (`AlignedBytes` / `Arc<ShmRegion>`) must outlive `binding`.
unsafe fn bind_input_borrowed(
    binding: &mut IoBinding,
    name: &str,
    value: &SessionInputValue<'_>,
) -> Result<(), EngineError> {
    let c_name = CString::new(name).map_err(|_| {
        EngineError::InvalidArgument(format!("input name {name:?} contains NUL byte"))
    })?;
    // SAFETY: `binding.ptr_mut()` and `value.ptr()` are valid non-null ORT handles, `c_name` is
    // NUL-terminated, and the caller guarantees `value` and its backing storage outlive `binding`.
    let status = unsafe { (ort::api().BindInput)(binding.ptr_mut(), c_name.as_ptr(), value.ptr()) };
    // SAFETY: `status` was returned directly by `OrtApi::BindInput`.
    unsafe { ort::Error::result_from_status(status) }
        .map_err(|err| EngineError::Runtime(format!("IoBinding::BindInput({name:?}): {err}")))
}

enum OutputAction<'a> {
    AlreadyInShm {
        dtype: TensorDType,
        shape: Vec<i64>,
        byte_len: usize,
    },
    CopyToShm {
        region: &'a ShmRegion,
        offset: u64,
        byte_size: usize,
    },
    ExtractRaw,
}

/// Materializes all requested outputs from `ort_outputs`:
/// - `ShmZeroCopy` outputs whose `data_ptr()` matches the bound `/dev/shm` pointer finish with
///   zero copies and without reading shared memory;
/// - `ShmDirectCopy` outputs (and any pre-bound output ORT redirected to its own buffer) are
///   capacity-checked before writing and copied straight into `region.write_disjoint` in a single
///   copy with no intermediate `Vec<u8>`;
/// - `Raw` outputs extract into owned `Vec<u8>` for gRPC `raw_output_contents`.
///
/// # Safety
/// Every `ShmRegion` span in `planned` must be disjoint from every other input/output span.
unsafe fn finalize_ort_outputs<'a>(
    model_name: &str,
    planned: &[PlannedOutput<'a>],
    ort_outputs: &SessionOutputs<'_>,
) -> Result<Vec<InferOutput>, EngineError> {
    let mut actions: Vec<(&'a str, &ort::value::DynValue, OutputAction<'a>)> =
        Vec::with_capacity(planned.len());

    // Pass 1: validate every output's existence and shm capacity before mutating any fallback shm.
    for item in planned {
        let val = ort_outputs.get(item.name).ok_or_else(|| {
            EngineError::InvalidArgument(format!(
                "requested output {:?} not produced by model {model_name:?}",
                item.name
            ))
        })?;
        let action = match item.plan {
            OutputPlan::Raw => OutputAction::ExtractRaw,
            OutputPlan::ShmZeroCopy {
                region,
                offset,
                byte_size,
                ptr,
                expected_bytes,
            } => {
                let (dtype, shape, byte_len) = extract_output_tensor_meta(item.name, val)?;
                let actual_ptr = output_tensor_data_ptr(item.name, val)?;
                if actual_ptr == ptr.cast_const() {
                    if byte_len > expected_bytes {
                        return Err(EngineError::Runtime(format!(
                            "ORT bound output {:?} reported {byte_len} bytes exceeding bound buffer {expected_bytes}",
                            item.name
                        )));
                    }
                    OutputAction::AlreadyInShm {
                        dtype,
                        shape,
                        byte_len,
                    }
                } else {
                    if byte_len > byte_size {
                        return Err(EngineError::InvalidArgument(format!(
                            "output {:?} produced {byte_len} bytes exceeding shared_memory_byte_size {byte_size}",
                            item.name
                        )));
                    }
                    OutputAction::CopyToShm {
                        region,
                        offset,
                        byte_size,
                    }
                }
            }
            OutputPlan::ShmDirectCopy {
                region,
                offset,
                byte_size,
            } => {
                let (_, _, byte_len) = extract_output_tensor_meta(item.name, val)?;
                if byte_len > byte_size {
                    return Err(EngineError::InvalidArgument(format!(
                        "output {:?} produced {byte_len} bytes exceeding shared_memory_byte_size {byte_size}",
                        item.name
                    )));
                }
                OutputAction::CopyToShm {
                    region,
                    offset,
                    byte_size,
                }
            }
        };
        actions.push((item.name, val, action));
    }

    // Pass 2: materialize outputs after all capacities succeeded.
    let mut results = Vec::with_capacity(actions.len());
    for (name, val, action) in actions {
        match action {
            OutputAction::AlreadyInShm {
                dtype,
                shape,
                byte_len,
            } => {
                results.push(InferOutput {
                    name: name.to_owned(),
                    dtype,
                    shape,
                    data: OutputData::ShmWritten { byte_len },
                });
            }
            OutputAction::CopyToShm {
                region,
                offset,
                byte_size,
            } => {
                // SAFETY: Caller verified disjoint shm spans and `val` resides in ORT's private
                // CPU output buffer (either `bind_output_to_device` or non-matching `actual_ptr`).
                let out =
                    unsafe { write_output_value_to_shm(name, val, region, offset, byte_size) }?;
                results.push(out);
            }
            OutputAction::ExtractRaw => {
                results.push(extract_output_value(name, val)?);
            }
        }
    }
    Ok(results)
}

/// Selects Bionic `mallopt` purge parameter: `M_PURGE_ALL` (-104) on Android 14+ (API 34+),
/// `M_PURGE` (-101) on Android 10–13 (API 29–33).
#[cfg(any(target_os = "android", test))]
pub(crate) const fn preferred_android_mallopt_purge_param(api_level: i32) -> i32 {
    if api_level >= 34 {
        ANDROID_M_PURGE_ALL
    } else {
        ANDROID_M_PURGE
    }
}

fn purge_allocator_memory() {
    #[cfg(target_os = "android")]
    {
        static API_LEVEL: OnceLock<i32> = OnceLock::new();
        let api = *API_LEVEL.get_or_init(|| {
            // SAFETY: Thread-safe Bionic API 29+ symbol (`minSdk = 29`).
            unsafe { ndk_sys::android_get_device_api_level() }
        });
        let preferred = preferred_android_mallopt_purge_param(api);
        // SAFETY: Bionic `mallopt` (public since API 26) with `M_PURGE_ALL`/`M_PURGE` is a
        // thread-safe advisory allocator page-reclaim hint.
        unsafe {
            if ndk_sys::mallopt(preferred, 0) == 0 && preferred != ANDROID_M_PURGE {
                let _ = ndk_sys::mallopt(ANDROID_M_PURGE, 0);
            }
        }
    }
}

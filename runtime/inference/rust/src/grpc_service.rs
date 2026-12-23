//! KServe v2 (`inference.GRPCInferenceService`) implementation isolated per container.

use std::{
    collections::HashMap,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use asl_foundation::sync::MutexUnpoisonExt;
use tokio_stream::Stream;
use tonic::{Request, Response, Status, Streaming};

use crate::{
    backend::{EngineError, InferInput, InferenceEngine, LoadOptions, LoadedModel},
    proto::{
        TensorDType, checked_tensor_byte_size,
        inference::{
            CudaSharedMemoryRegisterRequest, CudaSharedMemoryRegisterResponse,
            CudaSharedMemoryStatusRequest, CudaSharedMemoryStatusResponse,
            CudaSharedMemoryUnregisterRequest, CudaSharedMemoryUnregisterResponse, InferParameter,
            LogSettingsRequest, LogSettingsResponse, ModelConfigRequest, ModelConfigResponse,
            ModelInferRequest, ModelInferResponse, ModelMetadataRequest, ModelMetadataResponse,
            ModelReadyRequest, ModelReadyResponse, ModelStatisticsRequest, ModelStatisticsResponse,
            ModelStreamInferResponse, RepositoryIndexRequest, RepositoryIndexResponse,
            RepositoryModelLoadRequest, RepositoryModelLoadResponse, RepositoryModelUnloadRequest,
            RepositoryModelUnloadResponse, ServerLiveRequest, ServerLiveResponse,
            ServerMetadataRequest, ServerMetadataResponse, ServerReadyRequest, ServerReadyResponse,
            SystemSharedMemoryRegisterRequest, SystemSharedMemoryRegisterResponse,
            SystemSharedMemoryStatusRequest, SystemSharedMemoryStatusResponse,
            SystemSharedMemoryUnregisterRequest, SystemSharedMemoryUnregisterResponse,
            TraceSettingRequest, TraceSettingResponse,
            grpc_inference_service_server::GrpcInferenceService, infer_parameter,
            model_infer_response::InferOutputTensor, model_metadata_response::TensorMetadata,
            model_repository_parameter, repository_index_response::ModelIndex,
            system_shared_memory_status_response::RegionStatus,
        },
    },
    repo::{RepoError, scan_repository, stage_model_from_repo, validate_model_name},
    shm::{ShmError, ShmPeer, ShmRegion, normalize_shm_key, validate_no_shm_overlap},
};

const SERVER_NAME: &str = "asl-inference";
const SERVER_VERSION: &str = "1.0.0";
const SERVER_EXTENSIONS: &[&str] = &[
    "model_repository",
    "model_configuration",
    "system_shared_memory",
];

/// Per-container state isolated behind one dedicated Unix domain socket listener.
pub struct ContainerContext {
    pub container_key: String,
    pub models_dir: PathBuf,
    pub staging_dir: PathBuf,
    pub engine: Arc<dyn InferenceEngine>,
    pub shm_peer: Arc<dyn ShmPeer>,
    pub models: Mutex<HashMap<String, Arc<dyn LoadedModel>>>,
    pub shm_regions: Mutex<HashMap<String, Arc<ShmRegion>>>,
    pub active_requests: Arc<AtomicUsize>,
    pub activity_notify: Arc<dyn Fn() + Send + Sync>,
}

impl ContainerContext {
    pub fn clear_state(&self) {
        self.models.lock_unpoison().clear();
        self.shm_regions.lock_unpoison().clear();
        (self.activity_notify)();
    }

    pub fn has_loaded_models(&self) -> bool {
        !self.models.lock_unpoison().is_empty()
    }

    fn get_model(&self, name: &str, version: &str) -> Result<Arc<dyn LoadedModel>, Status> {
        let model = self
            .models
            .lock_unpoison()
            .get(name)
            .cloned()
            .ok_or_else(|| Status::not_found(format!("model {name:?} is not loaded")))?;
        if !version.is_empty() && model.version() != version {
            return Err(Status::not_found(format!(
                "model {name:?} version {version:?} is not loaded (active version {:?})",
                model.version()
            )));
        }
        Ok(model)
    }
}

/// Tonic gRPC service bound to a single [`ContainerContext`].
pub struct ContainerGrpcService {
    ctx: Arc<ContainerContext>,
}

impl ContainerGrpcService {
    pub fn new(ctx: Arc<ContainerContext>) -> Self {
        Self { ctx }
    }
}

struct InFlightGuard {
    counter: Arc<AtomicUsize>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

impl InFlightGuard {
    fn enter(ctx: &ContainerContext) -> Self {
        ctx.active_requests.fetch_add(1, Ordering::AcqRel);
        (ctx.activity_notify)();
        Self {
            counter: Arc::clone(&ctx.active_requests),
            notify: Arc::clone(&ctx.activity_notify),
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
        (self.notify)();
    }
}

struct ShmParamSpec {
    region_name: String,
    offset: u64,
    byte_size: usize,
}

fn parse_shm_params(
    params: &HashMap<String, InferParameter>,
) -> Result<Option<ShmParamSpec>, Status> {
    let Some(region_param) = params.get("shared_memory_region") else {
        if params.contains_key("shared_memory_byte_size")
            || params.contains_key("shared_memory_offset")
        {
            return Err(Status::invalid_argument(
                "shared_memory_byte_size/offset require shared_memory_region",
            ));
        }
        return Ok(None);
    };

    let region_name = match &region_param.parameter_choice {
        Some(infer_parameter::ParameterChoice::StringParam(s)) if !s.is_empty() => s.clone(),
        _ => {
            return Err(Status::invalid_argument(
                "shared_memory_region must be a non-empty string_param",
            ));
        }
    };

    let byte_size_i64 = match params
        .get("shared_memory_byte_size")
        .and_then(|p| p.parameter_choice.as_ref())
    {
        Some(infer_parameter::ParameterChoice::Int64Param(v)) if *v > 0 => *v,
        _ => {
            return Err(Status::invalid_argument(
                "shared_memory_byte_size must be a positive int64_param",
            ));
        }
    };
    let byte_size = usize::try_from(byte_size_i64)
        .map_err(|_| Status::invalid_argument("shared_memory_byte_size overflows usize"))?;

    let offset = match params.get("shared_memory_offset") {
        None => 0u64,
        Some(p) => match &p.parameter_choice {
            Some(infer_parameter::ParameterChoice::Int64Param(v)) if *v >= 0 => *v as u64,
            _ => {
                return Err(Status::invalid_argument(
                    "shared_memory_offset must be a non-negative int64_param",
                ));
            }
        },
    };

    Ok(Some(ShmParamSpec {
        region_name,
        offset,
        byte_size,
    }))
}

fn has_typed_contents(contents: &crate::proto::inference::InferTensorContents) -> bool {
    !contents.bool_contents.is_empty()
        || !contents.int_contents.is_empty()
        || !contents.int64_contents.is_empty()
        || !contents.uint_contents.is_empty()
        || !contents.uint64_contents.is_empty()
        || !contents.fp32_contents.is_empty()
        || !contents.fp64_contents.is_empty()
        || !contents.bytes_contents.is_empty()
}

enum ResolvedInputSource {
    Raw(Vec<u8>),
    Shm {
        region: Arc<ShmRegion>,
        offset: u64,
        byte_size: usize,
    },
}

struct ResolvedInput {
    name: String,
    dtype: TensorDType,
    shape: Vec<i64>,
    source: ResolvedInputSource,
}

struct ResolvedOutputTarget {
    name: String,
    shm: Option<(Arc<ShmRegion>, u64, usize)>,
}

fn map_repo_error(err: RepoError) -> Status {
    match err {
        RepoError::InvalidName { .. }
        | RepoError::InvalidConfig { .. }
        | RepoError::UnsafePath { .. } => Status::invalid_argument(err.to_string()),
        RepoError::NotFound { .. } => Status::not_found(err.to_string()),
        RepoError::Io(e) => Status::internal(e.to_string()),
    }
}

fn map_shm_error(err: ShmError) -> Status {
    match err {
        ShmError::InvalidArgument(_) => Status::invalid_argument(err.to_string()),
        ShmError::NotFound(_) => Status::not_found(err.to_string()),
        ShmError::AlreadyExists(_) => Status::already_exists(err.to_string()),
        ShmError::FailedPrecondition(_) => Status::failed_precondition(err.to_string()),
        ShmError::Internal(_) => Status::internal(err.to_string()),
    }
}

fn map_engine_error(err: EngineError) -> Status {
    match err {
        EngineError::InvalidArgument(_) => Status::invalid_argument(err.to_string()),
        EngineError::Unavailable(_) => Status::unavailable(err.to_string()),
        EngineError::Runtime(_) => Status::internal(err.to_string()),
    }
}

#[async_trait::async_trait]
impl GrpcInferenceService for ContainerGrpcService {
    type ModelStreamInferStream =
        Pin<Box<dyn Stream<Item = Result<ModelStreamInferResponse, Status>> + Send + 'static>>;

    async fn server_live(
        &self,
        _request: Request<ServerLiveRequest>,
    ) -> Result<Response<ServerLiveResponse>, Status> {
        Ok(Response::new(ServerLiveResponse { live: true }))
    }

    async fn server_ready(
        &self,
        _request: Request<ServerReadyRequest>,
    ) -> Result<Response<ServerReadyResponse>, Status> {
        Ok(Response::new(ServerReadyResponse { ready: true }))
    }

    async fn model_ready(
        &self,
        request: Request<ModelReadyRequest>,
    ) -> Result<Response<ModelReadyResponse>, Status> {
        let req = request.into_inner();
        let ready = self.ctx.get_model(&req.name, &req.version).is_ok();
        Ok(Response::new(ModelReadyResponse { ready }))
    }

    async fn server_metadata(
        &self,
        _request: Request<ServerMetadataRequest>,
    ) -> Result<Response<ServerMetadataResponse>, Status> {
        Ok(Response::new(ServerMetadataResponse {
            name: SERVER_NAME.to_owned(),
            version: SERVER_VERSION.to_owned(),
            extensions: SERVER_EXTENSIONS.iter().map(|&s| s.to_owned()).collect(),
        }))
    }

    async fn model_metadata(
        &self,
        request: Request<ModelMetadataRequest>,
    ) -> Result<Response<ModelMetadataResponse>, Status> {
        let req = request.into_inner();
        let model = self.ctx.get_model(&req.name, &req.version)?;
        Ok(Response::new(ModelMetadataResponse {
            name: model.name().to_owned(),
            versions: vec![model.version().to_owned()],
            platform: "onnxruntime_onnx".to_owned(),
            inputs: model
                .inputs()
                .iter()
                .map(|t| TensorMetadata {
                    name: t.name.clone(),
                    datatype: t.dtype.as_kserve_name().to_owned(),
                    shape: t.shape.clone(),
                })
                .collect(),
            outputs: model
                .outputs()
                .iter()
                .map(|t| TensorMetadata {
                    name: t.name.clone(),
                    datatype: t.dtype.as_kserve_name().to_owned(),
                    shape: t.shape.clone(),
                })
                .collect(),
        }))
    }

    async fn model_infer(
        &self,
        request: Request<ModelInferRequest>,
    ) -> Result<Response<ModelInferResponse>, Status> {
        let _inflight = InFlightGuard::enter(&self.ctx);
        let req = request.into_inner();
        let model = self.ctx.get_model(&req.model_name, &req.model_version)?;

        let mut shm_specs: Vec<Option<ShmParamSpec>> = Vec::with_capacity(req.inputs.len());
        let mut raw_input_count = 0usize;
        for inp in &req.inputs {
            if inp.contents.as_ref().is_some_and(has_typed_contents) {
                return Err(Status::unimplemented(
                    "typed InferTensorContents is unimplemented; use raw_input_contents or system shared memory",
                ));
            }
            let spec = parse_shm_params(&inp.parameters)?;
            if spec.is_none() {
                raw_input_count += 1;
            }
            shm_specs.push(spec);
        }

        // Support both aligned raw_input_contents (len == inputs.len(), empty entries for shm)
        // and compact raw_input_contents (len == raw_input_count).
        let raw_mode_aligned = if req.raw_input_contents.len() == req.inputs.len() {
            true
        } else if req.raw_input_contents.len() == raw_input_count {
            false
        } else {
            return Err(Status::invalid_argument(format!(
                "raw_input_contents length {} matches neither inputs ({}) nor non-shm inputs ({})",
                req.raw_input_contents.len(),
                req.inputs.len(),
                raw_input_count
            )));
        };

        let mut raw_iter = req.raw_input_contents.into_iter();
        let mut resolved_inputs = Vec::with_capacity(req.inputs.len());
        let mut shm_spans: Vec<(String, u64, u64, bool)> = Vec::new();

        {
            let shm_map = self.ctx.shm_regions.lock_unpoison();
            for (inp, shm_opt) in req.inputs.into_iter().zip(shm_specs) {
                let dtype = TensorDType::from_kserve_name(&inp.datatype).ok_or_else(|| {
                    Status::invalid_argument(format!(
                        "unsupported input datatype {:?} for {:?}",
                        inp.datatype, inp.name
                    ))
                })?;
                let expected_bytes = checked_tensor_byte_size(dtype, &inp.shape)
                    .map_err(Status::invalid_argument)?;

                let source = match shm_opt {
                    Some(spec) => {
                        if raw_mode_aligned {
                            let raw_placeholder = raw_iter.next().unwrap_or_default();
                            if !raw_placeholder.is_empty() {
                                return Err(Status::invalid_argument(format!(
                                    "input {:?} specifies both shared_memory_region and raw bytes",
                                    inp.name
                                )));
                            }
                        }
                        if spec.byte_size != expected_bytes {
                            return Err(Status::invalid_argument(format!(
                                "input {:?} shared_memory_byte_size {} != expected {} for {:?} {:?}",
                                inp.name, spec.byte_size, expected_bytes, dtype, inp.shape
                            )));
                        }
                        let region = shm_map.get(&spec.region_name).cloned().ok_or_else(|| {
                            Status::not_found(format!(
                                "shared memory region {:?} not registered",
                                spec.region_name
                            ))
                        })?;
                        // Pre-validate range before launching inference.
                        let _ = region
                            .slice(spec.offset, spec.byte_size)
                            .map_err(map_shm_error)?;
                        shm_spans.push((
                            spec.region_name,
                            spec.offset,
                            spec.byte_size as u64,
                            false,
                        ));
                        ResolvedInputSource::Shm {
                            region,
                            offset: spec.offset,
                            byte_size: spec.byte_size,
                        }
                    }
                    None => {
                        let bytes = raw_iter.next().ok_or_else(|| {
                            Status::invalid_argument(format!(
                                "missing raw_input_contents entry for {:?}",
                                inp.name
                            ))
                        })?;
                        if bytes.len() != expected_bytes {
                            return Err(Status::invalid_argument(format!(
                                "input {:?} raw byte size {} != expected {} for {:?} {:?}",
                                inp.name,
                                bytes.len(),
                                expected_bytes,
                                dtype,
                                inp.shape
                            )));
                        }
                        ResolvedInputSource::Raw(bytes)
                    }
                };

                resolved_inputs.push(ResolvedInput {
                    name: inp.name,
                    dtype,
                    shape: inp.shape,
                    source,
                });
            }
        }

        let mut resolved_outputs = Vec::new();
        {
            let shm_map = self.ctx.shm_regions.lock_unpoison();
            if req.outputs.is_empty() {
                for out_meta in model.outputs() {
                    resolved_outputs.push(ResolvedOutputTarget {
                        name: out_meta.name.clone(),
                        shm: None,
                    });
                }
            } else {
                for out_req in req.outputs {
                    let shm_target = match parse_shm_params(&out_req.parameters)? {
                        Some(spec) => {
                            let region =
                                shm_map.get(&spec.region_name).cloned().ok_or_else(|| {
                                    Status::not_found(format!(
                                        "shared memory region {:?} not registered",
                                        spec.region_name
                                    ))
                                })?;
                            let _ = region
                                .slice(spec.offset, spec.byte_size)
                                .map_err(map_shm_error)?;
                            shm_spans.push((
                                spec.region_name,
                                spec.offset,
                                spec.byte_size as u64,
                                true,
                            ));
                            Some((region, spec.offset, spec.byte_size))
                        }
                        None => None,
                    };
                    resolved_outputs.push(ResolvedOutputTarget {
                        name: out_req.name,
                        shm: shm_target,
                    });
                }
            }
        }

        let span_refs: Vec<(&str, u64, u64, bool)> = shm_spans
            .iter()
            .map(|(r, off, len, is_out)| (r.as_str(), *off, *len, *is_out))
            .collect();
        validate_no_shm_overlap(&span_refs).map_err(map_shm_error)?;

        let requested_names: Vec<String> =
            resolved_outputs.iter().map(|o| o.name.clone()).collect();
        let model_for_run = Arc::clone(&model);
        let outputs = tokio::task::spawn_blocking(
            move || -> Result<Vec<crate::backend::InferOutput>, Status> {
                let mut input_views = Vec::with_capacity(resolved_inputs.len());
                for inp in &resolved_inputs {
                    let bytes = match &inp.source {
                        ResolvedInputSource::Raw(v) => v.as_slice(),
                        ResolvedInputSource::Shm {
                            region,
                            offset,
                            byte_size,
                        } => region.slice(*offset, *byte_size).map_err(map_shm_error)?,
                    };
                    input_views.push(InferInput {
                        name: &inp.name,
                        dtype: inp.dtype,
                        shape: &inp.shape,
                        bytes,
                    });
                }
                model_for_run
                    .run(&input_views, &requested_names)
                    .map_err(map_engine_error)
            },
        )
        .await
        .map_err(|err| Status::internal(format!("inference worker panicked: {err}")))??;

        let any_raw_output = resolved_outputs.iter().any(|target| target.shm.is_none());
        let mut resp_outputs = Vec::with_capacity(outputs.len());
        let mut raw_output_contents = if any_raw_output {
            Vec::with_capacity(outputs.len())
        } else {
            Vec::new()
        };

        for (target, out) in resolved_outputs.into_iter().zip(outputs) {
            resp_outputs.push(InferOutputTensor {
                name: out.name,
                datatype: out.dtype.as_kserve_name().to_owned(),
                shape: out.shape,
                parameters: HashMap::new(),
                contents: None,
            });
            match target.shm {
                Some((region, offset, byte_size)) => {
                    if out.bytes.len() > byte_size {
                        return Err(Status::invalid_argument(format!(
                            "output {:?} produced {} bytes exceeding shared_memory_byte_size {}",
                            target.name,
                            out.bytes.len(),
                            byte_size
                        )));
                    }
                    // SAFETY: `validate_no_shm_overlap` verified this output span does not
                    // overlap any other input or output span in the same region, and `region`
                    // is held alive by `Arc` while `out.bytes.len() <= byte_size`.
                    unsafe {
                        region
                            .write_disjoint(offset, &out.bytes)
                            .map_err(map_shm_error)?;
                    }
                    if any_raw_output {
                        raw_output_contents.push(Vec::new());
                    }
                }
                None => {
                    raw_output_contents.push(out.bytes);
                }
            }
        }

        Ok(Response::new(ModelInferResponse {
            model_name: model.name().to_owned(),
            model_version: model.version().to_owned(),
            id: req.id,
            parameters: HashMap::new(),
            outputs: resp_outputs,
            raw_output_contents,
        }))
    }

    async fn model_stream_infer(
        &self,
        _request: Request<Streaming<ModelInferRequest>>,
    ) -> Result<Response<Self::ModelStreamInferStream>, Status> {
        Err(Status::unimplemented("ModelStreamInfer is not implemented"))
    }

    async fn model_config(
        &self,
        request: Request<ModelConfigRequest>,
    ) -> Result<Response<ModelConfigResponse>, Status> {
        let req = request.into_inner();
        let model = self.ctx.get_model(&req.name, &req.version)?;
        Ok(Response::new(ModelConfigResponse {
            config: Some(model.config().clone()),
        }))
    }

    async fn model_statistics(
        &self,
        _request: Request<ModelStatisticsRequest>,
    ) -> Result<Response<ModelStatisticsResponse>, Status> {
        Err(Status::unimplemented("ModelStatistics is not implemented"))
    }

    async fn repository_index(
        &self,
        request: Request<RepositoryIndexRequest>,
    ) -> Result<Response<RepositoryIndexResponse>, Status> {
        let req = request.into_inner();
        let models_dir = self.ctx.models_dir.clone();
        let disk_entries = tokio::task::spawn_blocking(move || scan_repository(&models_dir))
            .await
            .map_err(|err| Status::internal(format!("scan_repository task failed: {err}")))?
            .map_err(map_repo_error)?;

        let loaded_snapshot: HashMap<String, String> = self
            .ctx
            .models
            .lock_unpoison()
            .iter()
            .map(|(k, v)| (k.clone(), v.version().to_owned()))
            .collect();

        let mut models = Vec::new();
        for entry in disk_entries {
            if let Some(loaded_ver) = loaded_snapshot.get(&entry.name) {
                models.push(ModelIndex {
                    name: entry.name,
                    version: loaded_ver.clone(),
                    state: "READY".to_owned(),
                    reason: String::new(),
                });
            } else if !req.ready {
                models.push(ModelIndex {
                    name: entry.name,
                    version: entry.latest_version.unwrap_or_default(),
                    state: String::new(),
                    reason: String::new(),
                });
            }
        }
        Ok(Response::new(RepositoryIndexResponse { models }))
    }

    async fn repository_model_load(
        &self,
        request: Request<RepositoryModelLoadRequest>,
    ) -> Result<Response<RepositoryModelLoadResponse>, Status> {
        let _inflight = InFlightGuard::enter(&self.ctx);
        let req = request.into_inner();
        validate_model_name(&req.model_name).map_err(map_repo_error)?;

        let mut load_opts = LoadOptions::default();
        for (key, param) in req.parameters {
            let value = match param.parameter_choice {
                Some(model_repository_parameter::ParameterChoice::StringParam(s)) => s,
                Some(model_repository_parameter::ParameterChoice::BoolParam(b)) => b.to_string(),
                Some(model_repository_parameter::ParameterChoice::Int64Param(i)) => i.to_string(),
                _ => continue,
            };
            if key == "backend" || key == "provider" {
                load_opts.backend = value;
            } else {
                load_opts.ep_options.insert(key, value);
            }
        }

        let models_dir = self.ctx.models_dir.clone();
        let staging_dir = self.ctx.staging_dir.clone();
        let container_key = self.ctx.container_key.clone();
        let model_name = req.model_name.clone();
        let engine = Arc::clone(&self.ctx.engine);

        let loaded =
            tokio::task::spawn_blocking(move || -> Result<Arc<dyn LoadedModel>, Status> {
                let staged =
                    stage_model_from_repo(&models_dir, &staging_dir, &container_key, &model_name)
                        .map_err(map_repo_error)?;
                engine
                    .load_model(staged, &load_opts)
                    .map_err(map_engine_error)
            })
            .await
            .map_err(|err| Status::internal(format!("model load task panicked: {err}")))??;

        log::info!(
            "loaded model {:?} v{} for container {} on {}",
            loaded.name(),
            loaded.version(),
            self.ctx.container_key,
            loaded.active_backend()
        );
        self.ctx
            .models
            .lock_unpoison()
            .insert(req.model_name, loaded);
        (self.ctx.activity_notify)();
        Ok(Response::new(RepositoryModelLoadResponse {}))
    }

    async fn repository_model_unload(
        &self,
        request: Request<RepositoryModelUnloadRequest>,
    ) -> Result<Response<RepositoryModelUnloadResponse>, Status> {
        let req = request.into_inner();
        validate_model_name(&req.model_name).map_err(map_repo_error)?;
        let removed = self.ctx.models.lock_unpoison().remove(&req.model_name);
        if removed.is_none() {
            return Err(Status::not_found(format!(
                "model {:?} is not loaded",
                req.model_name
            )));
        }
        (self.ctx.activity_notify)();
        Ok(Response::new(RepositoryModelUnloadResponse {}))
    }

    async fn system_shared_memory_status(
        &self,
        request: Request<SystemSharedMemoryStatusRequest>,
    ) -> Result<Response<SystemSharedMemoryStatusResponse>, Status> {
        let req = request.into_inner();
        let guard = self.ctx.shm_regions.lock_unpoison();
        let mut regions = HashMap::new();
        if req.name.is_empty() {
            for (name, reg) in guard.iter() {
                regions.insert(
                    name.clone(),
                    RegionStatus {
                        name: reg.name.clone(),
                        key: reg.key.clone(),
                        offset: reg.offset,
                        byte_size: reg.byte_size,
                    },
                );
            }
        } else {
            let reg = guard.get(&req.name).ok_or_else(|| {
                Status::not_found(format!("shared memory region {:?} not found", req.name))
            })?;
            regions.insert(
                req.name,
                RegionStatus {
                    name: reg.name.clone(),
                    key: reg.key.clone(),
                    offset: reg.offset,
                    byte_size: reg.byte_size,
                },
            );
        }
        Ok(Response::new(SystemSharedMemoryStatusResponse { regions }))
    }

    async fn system_shared_memory_register(
        &self,
        request: Request<SystemSharedMemoryRegisterRequest>,
    ) -> Result<Response<SystemSharedMemoryRegisterResponse>, Status> {
        let _inflight = InFlightGuard::enter(&self.ctx);
        let req = request.into_inner();
        if req.name.is_empty() {
            return Err(Status::invalid_argument(
                "shared memory region name must not be empty",
            ));
        }
        if req.byte_size == 0 {
            return Err(Status::invalid_argument(
                "shared memory byte_size must be > 0",
            ));
        }
        let clean_key = normalize_shm_key(&req.key)
            .map_err(map_shm_error)?
            .to_owned();
        if self.ctx.shm_regions.lock_unpoison().contains_key(&req.name) {
            return Err(Status::already_exists(format!(
                "shared memory region {:?} is already registered",
                req.name
            )));
        }

        let fd = self
            .ctx
            .shm_peer
            .lookup_memfd(&clean_key)
            .await
            .map_err(map_shm_error)?;

        let region = Arc::new(
            ShmRegion::from_memfd(req.name.clone(), req.key, fd, req.offset, req.byte_size)
                .map_err(map_shm_error)?,
        );
        let mut guard = self.ctx.shm_regions.lock_unpoison();
        if guard.contains_key(&req.name) {
            return Err(Status::already_exists(format!(
                "shared memory region {:?} is already registered",
                req.name
            )));
        }
        guard.insert(req.name, region);
        Ok(Response::new(SystemSharedMemoryRegisterResponse {}))
    }

    async fn system_shared_memory_unregister(
        &self,
        request: Request<SystemSharedMemoryUnregisterRequest>,
    ) -> Result<Response<SystemSharedMemoryUnregisterResponse>, Status> {
        let req = request.into_inner();
        let mut guard = self.ctx.shm_regions.lock_unpoison();
        if req.name.is_empty() {
            guard.clear();
        } else if guard.remove(&req.name).is_none() {
            return Err(Status::not_found(format!(
                "shared memory region {:?} is not registered",
                req.name
            )));
        }
        Ok(Response::new(SystemSharedMemoryUnregisterResponse {}))
    }

    async fn cuda_shared_memory_status(
        &self,
        _request: Request<CudaSharedMemoryStatusRequest>,
    ) -> Result<Response<CudaSharedMemoryStatusResponse>, Status> {
        Err(Status::unimplemented(
            "CudaSharedMemoryStatus is not supported",
        ))
    }

    async fn cuda_shared_memory_register(
        &self,
        _request: Request<CudaSharedMemoryRegisterRequest>,
    ) -> Result<Response<CudaSharedMemoryRegisterResponse>, Status> {
        Err(Status::unimplemented(
            "CudaSharedMemoryRegister is not supported",
        ))
    }

    async fn cuda_shared_memory_unregister(
        &self,
        _request: Request<CudaSharedMemoryUnregisterRequest>,
    ) -> Result<Response<CudaSharedMemoryUnregisterResponse>, Status> {
        Err(Status::unimplemented(
            "CudaSharedMemoryUnregister is not supported",
        ))
    }

    async fn trace_setting(
        &self,
        _request: Request<TraceSettingRequest>,
    ) -> Result<Response<TraceSettingResponse>, Status> {
        Err(Status::unimplemented("TraceSetting is not supported"))
    }

    async fn log_settings(
        &self,
        _request: Request<LogSettingsRequest>,
    ) -> Result<Response<LogSettingsResponse>, Status> {
        Err(Status::unimplemented("LogSettings is not supported"))
    }
}

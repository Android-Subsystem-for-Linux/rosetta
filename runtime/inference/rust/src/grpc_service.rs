//! KServe v2 (`inference.GRPCInferenceService`) implementation isolated per container.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use asl_foundation::sync::MutexUnpoisonExt;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};

use crate::{
    backend::{EngineError, InferenceEngine, LoadOptions, LoadedModel},
    infer::handle_model_infer,
    proto::inference::{
        CudaSharedMemoryRegisterRequest, CudaSharedMemoryRegisterResponse,
        CudaSharedMemoryStatusRequest, CudaSharedMemoryStatusResponse,
        CudaSharedMemoryUnregisterRequest, CudaSharedMemoryUnregisterResponse, LogSettingsRequest,
        LogSettingsResponse, ModelConfigRequest, ModelConfigResponse, ModelInferRequest,
        ModelInferResponse, ModelMetadataRequest, ModelMetadataResponse, ModelReadyRequest,
        ModelReadyResponse, ModelStatisticsRequest, ModelStatisticsResponse,
        ModelStreamInferResponse, RepositoryIndexRequest, RepositoryIndexResponse,
        RepositoryModelLoadRequest, RepositoryModelLoadResponse, RepositoryModelUnloadRequest,
        RepositoryModelUnloadResponse, ServerLiveRequest, ServerLiveResponse,
        ServerMetadataRequest, ServerMetadataResponse, ServerReadyRequest, ServerReadyResponse,
        SystemSharedMemoryRegisterRequest, SystemSharedMemoryRegisterResponse,
        SystemSharedMemoryStatusRequest, SystemSharedMemoryStatusResponse,
        SystemSharedMemoryUnregisterRequest, SystemSharedMemoryUnregisterResponse,
        TraceSettingRequest, TraceSettingResponse,
        grpc_inference_service_server::GrpcInferenceService,
        model_metadata_response::TensorMetadata, model_repository_parameter,
        repository_index_response::ModelIndex, system_shared_memory_status_response::RegionStatus,
    },
    repo::{RepoError, scan_repository, stage_model_from_repo, validate_model_name},
    shm::{ShmError, ShmPeer, ShmRegion, normalize_shm_key},
};

const SERVER_NAME: &str = "asl-inference";
const SERVER_VERSION: &str = "1.0.0";
const STREAM_INFER_CHANNEL_CAPACITY: usize = 16;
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

    pub(crate) fn get_model(
        &self,
        name: &str,
        version: &str,
    ) -> Result<Arc<dyn LoadedModel>, Status> {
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

pub(crate) struct InFlightGuard {
    counter: Arc<AtomicUsize>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

impl InFlightGuard {
    pub(crate) fn enter(ctx: &ContainerContext) -> Self {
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

fn map_repo_error(err: RepoError) -> Status {
    match err {
        RepoError::InvalidName { .. }
        | RepoError::InvalidConfig { .. }
        | RepoError::UnsafePath { .. } => Status::invalid_argument(err.to_string()),
        RepoError::NotFound { .. } => Status::not_found(err.to_string()),
        RepoError::Io(e) => Status::internal(e.to_string()),
    }
}

pub(crate) fn map_shm_error(err: ShmError) -> Status {
    match err {
        ShmError::InvalidArgument(_) => Status::invalid_argument(err.to_string()),
        ShmError::NotFound(_) => Status::not_found(err.to_string()),
        ShmError::AlreadyExists(_) => Status::already_exists(err.to_string()),
        ShmError::FailedPrecondition(_) => Status::failed_precondition(err.to_string()),
        ShmError::Internal(_) => Status::internal(err.to_string()),
    }
}

pub(crate) fn map_engine_error(err: EngineError) -> Status {
    match err {
        EngineError::InvalidArgument(_) => Status::invalid_argument(err.to_string()),
        EngineError::Unavailable(_) => Status::unavailable(err.to_string()),
        EngineError::Runtime(_) => Status::internal(err.to_string()),
    }
}

async fn run_stream_infer_frame(
    ctx: &Arc<ContainerContext>,
    req: ModelInferRequest,
) -> ModelStreamInferResponse {
    let model_name = req.model_name.clone();
    let model_version = req.model_version.clone();
    let id = req.id.clone();
    match handle_model_infer(ctx, req).await {
        Ok(infer_response) => ModelStreamInferResponse {
            error_message: String::new(),
            infer_response: Some(infer_response),
        },
        Err(status) => {
            let error_message = if status.message().is_empty() {
                status.code().to_string()
            } else {
                status.message().to_owned()
            };
            ModelStreamInferResponse {
                error_message,
                infer_response: Some(ModelInferResponse {
                    model_name,
                    model_version,
                    id,
                    ..Default::default()
                }),
            }
        }
    }
}

#[async_trait::async_trait]
impl GrpcInferenceService for ContainerGrpcService {
    type ModelStreamInferStream = ReceiverStream<Result<ModelStreamInferResponse, Status>>;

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
        let resp = handle_model_infer(&self.ctx, request.into_inner()).await?;
        Ok(Response::new(resp))
    }

    async fn model_stream_infer(
        &self,
        request: Request<Streaming<ModelInferRequest>>,
    ) -> Result<Response<Self::ModelStreamInferStream>, Status> {
        let mut inbound = request.into_inner();
        let ctx = Arc::clone(&self.ctx);
        let (tx, rx) = mpsc::channel(STREAM_INFER_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            loop {
                let next = tokio::select! {
                    biased;
                    () = tx.closed() => break,
                    item = inbound.message() => item,
                };
                let req = match next {
                    Ok(Some(req)) => req,
                    Ok(None) => break,
                    Err(status) => {
                        let _ = tx.send(Err(status)).await;
                        break;
                    }
                };
                let resp = run_stream_infer_frame(&ctx, req).await;
                if tx.send(Ok(resp)).await.is_err() {
                    break;
                }
            }
        });

        Ok(Response::new(ReceiverStream::new(rx)))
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

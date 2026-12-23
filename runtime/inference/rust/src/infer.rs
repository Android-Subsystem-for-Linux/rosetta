//! `ModelInfer` request resolution, shm span validation, execution, and output marshaling.

use std::{collections::HashMap, sync::Arc};

use asl_foundation::sync::MutexUnpoisonExt;
use tonic::Status;

use crate::{
    backend::{InferOutput, LoadedModel},
    grpc_service::{ContainerContext, InFlightGuard, map_engine_error, map_shm_error},
    proto::{
        TensorDType, checked_tensor_byte_size,
        inference::{
            InferParameter, InferTensorContents, ModelInferRequest, ModelInferResponse,
            infer_parameter, model_infer_response::InferOutputTensor,
        },
    },
    shm::{ShmRegion, validate_no_shm_overlap},
    tensor::{InferInput, InputData},
};

struct ShmParamSpec {
    region_name: String,
    offset: u64,
    byte_size: usize,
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

type ShmSpanRecord = (String, u64, u64, bool);

pub(crate) async fn handle_model_infer(
    ctx: &Arc<ContainerContext>,
    req: ModelInferRequest,
) -> Result<ModelInferResponse, Status> {
    let _inflight = InFlightGuard::enter(ctx);
    let model = ctx.get_model(&req.model_name, &req.model_version)?;

    let mut shm_spans: Vec<ShmSpanRecord> = Vec::new();
    let resolved_inputs = resolve_inputs(ctx, req.inputs, req.raw_input_contents, &mut shm_spans)?;
    let resolved_outputs = resolve_outputs(ctx, &model, req.outputs, &mut shm_spans)?;

    let span_refs: Vec<(&str, u64, u64, bool)> = shm_spans
        .iter()
        .map(|(key, off, len, is_out)| (key.as_str(), *off, *len, *is_out))
        .collect();
    validate_no_shm_overlap(&span_refs).map_err(map_shm_error)?;

    let requested_names: Vec<String> = resolved_outputs.iter().map(|o| o.name.clone()).collect();
    let model_for_run = Arc::clone(&model);
    let outputs = tokio::task::spawn_blocking(move || -> Result<Vec<InferOutput>, Status> {
        let mut input_views = Vec::with_capacity(resolved_inputs.len());
        for inp in &resolved_inputs {
            let data = match &inp.source {
                ResolvedInputSource::Raw(v) => InputData::Raw(v.as_slice()),
                ResolvedInputSource::Shm {
                    region,
                    offset,
                    byte_size,
                } => {
                    let ptr = region.ptr_at(*offset, *byte_size).map_err(map_shm_error)?;
                    InputData::Shm {
                        ptr,
                        len: *byte_size,
                    }
                }
            };
            input_views.push(InferInput {
                name: &inp.name,
                dtype: inp.dtype,
                shape: &inp.shape,
                data,
            });
        }
        model_for_run
            .run(&input_views, &requested_names)
            .map_err(map_engine_error)
    })
    .await
    .map_err(|err| Status::internal(format!("inference worker panicked: {err}")))??;

    let (resp_outputs, raw_output_contents) = write_infer_outputs(resolved_outputs, outputs)?;

    Ok(ModelInferResponse {
        model_name: model.name().to_owned(),
        model_version: model.version().to_owned(),
        id: req.id,
        parameters: HashMap::new(),
        outputs: resp_outputs,
        raw_output_contents,
    })
}

fn resolve_inputs(
    ctx: &ContainerContext,
    inputs: Vec<crate::proto::inference::model_infer_request::InferInputTensor>,
    raw_input_contents: Vec<Vec<u8>>,
    shm_spans: &mut Vec<ShmSpanRecord>,
) -> Result<Vec<ResolvedInput>, Status> {
    let mut shm_specs: Vec<Option<ShmParamSpec>> = Vec::with_capacity(inputs.len());
    let mut raw_input_count = 0usize;
    for inp in &inputs {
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
    let raw_mode_aligned = if raw_input_contents.len() == inputs.len() {
        true
    } else if raw_input_contents.len() == raw_input_count {
        false
    } else {
        return Err(Status::invalid_argument(format!(
            "raw_input_contents length {} matches neither inputs ({}) nor non-shm inputs ({})",
            raw_input_contents.len(),
            inputs.len(),
            raw_input_count
        )));
    };

    let mut raw_iter = raw_input_contents.into_iter();
    let mut resolved_inputs = Vec::with_capacity(inputs.len());
    let shm_map = ctx.shm_regions.lock_unpoison();

    for (inp, shm_opt) in inputs.into_iter().zip(shm_specs) {
        let dtype = TensorDType::from_kserve_name(&inp.datatype).ok_or_else(|| {
            Status::invalid_argument(format!(
                "unsupported input datatype {:?} for {:?}",
                inp.datatype, inp.name
            ))
        })?;
        let expected_bytes =
            checked_tensor_byte_size(dtype, &inp.shape).map_err(Status::invalid_argument)?;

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
                let _ = region
                    .ptr_at(spec.offset, spec.byte_size)
                    .map_err(map_shm_error)?;
                shm_spans.push((
                    region.clean_key().to_owned(),
                    region.offset.saturating_add(spec.offset),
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
    Ok(resolved_inputs)
}

fn resolve_outputs(
    ctx: &ContainerContext,
    model: &Arc<dyn LoadedModel>,
    req_outputs: Vec<crate::proto::inference::model_infer_request::InferRequestedOutputTensor>,
    shm_spans: &mut Vec<ShmSpanRecord>,
) -> Result<Vec<ResolvedOutputTarget>, Status> {
    let mut resolved_outputs = Vec::new();
    let shm_map = ctx.shm_regions.lock_unpoison();
    if req_outputs.is_empty() {
        for out_meta in model.outputs() {
            resolved_outputs.push(ResolvedOutputTarget {
                name: out_meta.name.clone(),
                shm: None,
            });
        }
        return Ok(resolved_outputs);
    }

    for out_req in req_outputs {
        let shm_target = match parse_shm_params(&out_req.parameters)? {
            Some(spec) => {
                let region = shm_map.get(&spec.region_name).cloned().ok_or_else(|| {
                    Status::not_found(format!(
                        "shared memory region {:?} not registered",
                        spec.region_name
                    ))
                })?;
                let _ = region
                    .ptr_at(spec.offset, spec.byte_size)
                    .map_err(map_shm_error)?;
                shm_spans.push((
                    region.clean_key().to_owned(),
                    region.offset.saturating_add(spec.offset),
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
    Ok(resolved_outputs)
}

fn write_infer_outputs(
    resolved_outputs: Vec<ResolvedOutputTarget>,
    outputs: Vec<InferOutput>,
) -> Result<(Vec<InferOutputTensor>, Vec<Vec<u8>>), Status> {
    // Validate every shm output capacity before mutating any shared memory region.
    for (target, out) in resolved_outputs.iter().zip(&outputs) {
        if let Some((_, _, byte_size)) = &target.shm
            && out.bytes.len() > *byte_size
        {
            return Err(Status::invalid_argument(format!(
                "output {:?} produced {} bytes exceeding shared_memory_byte_size {}",
                target.name,
                out.bytes.len(),
                byte_size
            )));
        }
    }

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
            Some((region, offset, _)) => {
                // SAFETY: `validate_no_shm_overlap` verified this output span does not overlap
                // any other input or output span on the same backing `/dev/shm/<key>`, capacity
                // was validated above, and `region` is held alive by `Arc`.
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
    Ok((resp_outputs, raw_output_contents))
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

fn has_typed_contents(contents: &InferTensorContents) -> bool {
    !contents.bool_contents.is_empty()
        || !contents.int_contents.is_empty()
        || !contents.int64_contents.is_empty()
        || !contents.uint_contents.is_empty()
        || !contents.uint64_contents.is_empty()
        || !contents.fp32_contents.is_empty()
        || !contents.fp64_contents.is_empty()
        || !contents.bytes_contents.is_empty()
}

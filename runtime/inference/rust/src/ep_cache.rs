//! Generic plugin Execution Provider session builder, option formatting, hardware probing, and
//! content-addressed EPContext binary caching shared by all optional vendor NPU splits (Qualcomm
//! QNN, MediaTek NeuroPilot, etc.).

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use ort::{
    environment::Environment,
    memory::DeviceType,
    session::{Session, builder::GraphOptimizationLevel},
};
use prost::Message;
use xxhash_rust::xxh3::Xxh3;

use crate::{
    backend::{EngineError, ExternalEpSpec, LoadOptions, commit_payload},
    repo::StagedModelPayload,
};

static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) mod onnx_probe_proto {
    use prost::Message;

    #[derive(Message)]
    pub struct Dim {
        #[prost(int64, tag = "1")]
        pub dim_value: i64,
    }
    #[derive(Message)]
    pub struct Shape {
        #[prost(message, repeated, tag = "1")]
        pub dim: Vec<Dim>,
    }
    #[derive(Message)]
    pub struct TensorType {
        #[prost(int32, tag = "1")]
        pub elem_type: i32,
        #[prost(message, optional, tag = "2")]
        pub shape: Option<Shape>,
    }
    #[derive(Message)]
    pub struct TypeProto {
        #[prost(message, optional, tag = "1")]
        pub tensor_type: Option<TensorType>,
    }
    #[derive(Message)]
    pub struct ValueInfo {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(message, optional, tag = "2")]
        pub value_type: Option<TypeProto>,
    }
    #[derive(Message)]
    pub struct Node {
        #[prost(string, repeated, tag = "1")]
        pub input: Vec<String>,
        #[prost(string, repeated, tag = "2")]
        pub output: Vec<String>,
        #[prost(string, tag = "4")]
        pub op_type: String,
    }
    #[derive(Message)]
    pub struct Tensor {
        #[prost(int64, repeated, tag = "1")]
        pub dims: Vec<i64>,
        #[prost(int32, tag = "2")]
        pub data_type: i32,
        #[prost(string, tag = "8")]
        pub name: String,
        #[prost(bytes = "vec", tag = "9")]
        pub raw_data: Vec<u8>,
    }
    #[derive(Message)]
    pub struct Graph {
        #[prost(message, repeated, tag = "1")]
        pub node: Vec<Node>,
        #[prost(string, tag = "2")]
        pub name: String,
        #[prost(message, repeated, tag = "5")]
        pub initializer: Vec<Tensor>,
        #[prost(message, repeated, tag = "11")]
        pub input: Vec<ValueInfo>,
        #[prost(message, repeated, tag = "12")]
        pub output: Vec<ValueInfo>,
    }
    #[derive(Message)]
    pub struct OpsetImport {
        #[prost(int64, tag = "2")]
        pub version: i64,
    }
    #[derive(Message)]
    pub struct Model {
        #[prost(int64, tag = "1")]
        pub ir_version: i64,
        #[prost(message, optional, tag = "7")]
        pub graph: Option<Graph>,
        #[prost(message, repeated, tag = "8")]
        pub opset_import: Vec<OpsetImport>,
    }
}

/// Merges provider defaults with per-request overrides, normalizing keys by stripping any
/// `"<ep_name>."` prefix so prefixed overrides cleanly replace defaults, and dropping options
/// belonging to other EPs (such as built-in `nnapi_use_fp16` or `<OtherExecutionProvider>.*`).
pub(crate) fn merge_ep_options(
    ep_name: &str,
    defaults: &HashMap<String, String>,
    overrides: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = HashMap::with_capacity(defaults.len() + overrides.len());
    for (k, v) in defaults.iter().chain(overrides.iter()) {
        if let Some(norm) = normalize_ep_option_key(ep_name, k) {
            merged.insert(norm.to_owned(), v.clone());
        }
    }
    merged
}

/// Formats normalized EP provider options for `ort::SessionBuilder::with_devices`, which requires
/// every option key to be prefixed with `"<ep_name>."` before forwarding to
/// `SessionOptionsAppendExecutionProvider_V2`.
pub(crate) fn format_ep_device_options(
    ep_name: &str,
    normalized_opts: &HashMap<String, String>,
) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = normalized_opts
        .iter()
        .filter_map(|(k, v)| {
            let norm = normalize_ep_option_key(ep_name, k)?;
            Some((format!("{ep_name}.{norm}"), v.clone()))
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs
}

fn normalize_ep_option_key<'a>(ep_name: &str, key: &'a str) -> Option<&'a str> {
    if key.eq_ignore_ascii_case("nnapi_use_fp16") {
        return None;
    }
    if let Some((prefix, rest)) = key.split_once('.') {
        if prefix.eq_ignore_ascii_case(ep_name) {
            return (!rest.is_empty()).then_some(rest);
        }
        if prefix.ends_with("ExecutionProvider") {
            return None;
        }
    }
    (!key.is_empty()).then_some(key)
}

/// Computes a deterministic 128-bit hex fingerprint over model bytes, EP identity, library path,
/// and normalized provider options for content-addressed EPContext caching.
pub(crate) fn compute_ep_context_key(
    model_bytes: &[u8],
    ep_spec: &ExternalEpSpec,
    normalized_opts: &HashMap<String, String>,
) -> String {
    let mut hasher = Xxh3::new();
    hasher.update(&(model_bytes.len() as u64).to_le_bytes());
    hasher.update(model_bytes);
    hash_str(&mut hasher, &ep_spec.id);
    hash_str(&mut hasher, &ep_spec.ep_name);
    hash_str(&mut hasher, &ep_spec.library_path);
    hash_sorted_map(&mut hasher, normalized_opts);
    format!("{:032x}", hasher.digest128())
}

/// Returns `(final_cache_path, unique_temp_path)` inside `cache_dir` for atomic EPContext writes.
pub(crate) fn ep_context_cache_paths(cache_dir: &Path, key: &str) -> (PathBuf, PathBuf) {
    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let final_path = cache_dir.join(format!("{key}.ctx.onnx"));
    let tmp_path = cache_dir.join(format!(".{key}.tmp.{}.{seq}.ctx.onnx", std::process::id()));
    (final_path, tmp_path)
}

/// Verifies that an external plugin EP can actually initialize its hardware backend and claim a
/// minimal 4-node QDQ `UINT8` `MatMul` graph with `session.disable_cpu_ep_fallback = "1"`.
///
/// ONNX Runtime catches `OrtEp::GetCapability()` failures (such as `QnnHtp` failing FastRPC
/// initialization on non-HTP Qualcomm SoCs) and silently falls back 100% of nodes to the default
/// CPU EP. Using a quantized QDQ `UINT8` `MatMul` with constant weight initializer (rather than
/// elementwise `Relu` or `FLOAT16`) works uniformly across all supported NPU EPs: Qualcomm QNN
/// HTP v68–v85 (including v68 devices lacking native FP16) and MediaTek NeuroPilot v0.4.0 under
/// default options (compute-heavy op bypassing `compute_light_min_nodes = 16`).
pub(crate) fn probe_external_ep(
    env: &Environment,
    ep_spec: &ExternalEpSpec,
) -> Result<(), EngineError> {
    let normalized = merge_ep_options(&ep_spec.ep_name, &ep_spec.options, &HashMap::new());
    let opt_pairs = format_ep_device_options(&ep_spec.ep_name, &normalized);
    let mut builder = build_external_ep_session_builder(env, ep_spec, &opt_pairs, None)?
        .with_disable_cpu_fallback()
        .map_err(|err| EngineError::Runtime(format!("with_disable_cpu_fallback: {err}")))?;
    let probe_model = minimal_probe_onnx();
    builder.commit_from_memory(&probe_model).map_err(|err| {
        EngineError::Unavailable(format!(
            "external EP {} hardware probe failed: {err}",
            ep_spec.id
        ))
    })?;
    Ok(())
}

/// Encodes a spec-valid 4-node ONNX QDQ `UINT8` `MatMul` (`UINT8[1, 4] x const UINT8[4, 4] ->
/// UINT8[1, 4]`, IR v7, opset 13) model used to probe external plugin EPs without external files.
pub(crate) fn minimal_probe_onnx() -> Vec<u8> {
    use onnx_probe_proto::{
        Dim, Graph, Model, Node, OpsetImport, Shape, Tensor, TensorType, TypeProto, ValueInfo,
    };

    const FLOAT_ELEM_TYPE: i32 = 1; // TensorProto::FLOAT
    const UINT8_ELEM_TYPE: i32 = 2; // TensorProto::UINT8
    let make_io = |name: &str| ValueInfo {
        name: name.to_owned(),
        value_type: Some(TypeProto {
            tensor_type: Some(TensorType {
                elem_type: UINT8_ELEM_TYPE,
                shape: Some(Shape {
                    dim: vec![Dim { dim_value: 1 }, Dim { dim_value: 4 }],
                }),
            }),
        }),
    };
    let make_node = |op: &str, inputs: &[&str], output: &str| Node {
        input: inputs.iter().map(|&s| s.to_owned()).collect(),
        output: vec![output.to_owned()],
        op_type: op.to_owned(),
    };
    let scalar_scale = |name: &str| Tensor {
        dims: Vec::new(),
        data_type: FLOAT_ELEM_TYPE,
        name: name.to_owned(),
        // x_scale * w_scale (0.0001) < y_scale (0.01) satisfies NNAPI/Neuron multiplier < 1.0.
        raw_data: 0.01f32.to_le_bytes().to_vec(),
    };
    let scalar_zp = |name: &str| Tensor {
        dims: Vec::new(),
        data_type: UINT8_ELEM_TYPE,
        name: name.to_owned(),
        raw_data: vec![0u8],
    };
    let identity_w: Vec<u8> = (0..16).map(|i| u8::from(i / 4 == i % 4)).collect();

    Model {
        ir_version: 7,
        graph: Some(Graph {
            node: vec![
                make_node("DequantizeLinear", &["x", "x_scale", "x_zp"], "x_f"),
                make_node("DequantizeLinear", &["w", "w_scale", "w_zp"], "w_f"),
                make_node("MatMul", &["x_f", "w_f"], "y_f"),
                make_node("QuantizeLinear", &["y_f", "y_scale", "y_zp"], "y"),
            ],
            name: "ep_probe".to_owned(),
            initializer: vec![
                Tensor {
                    dims: vec![4, 4],
                    data_type: UINT8_ELEM_TYPE,
                    name: "w".to_owned(),
                    raw_data: identity_w,
                },
                scalar_scale("x_scale"),
                scalar_zp("x_zp"),
                scalar_scale("w_scale"),
                scalar_zp("w_zp"),
                scalar_scale("y_scale"),
                scalar_zp("y_zp"),
            ],
            input: vec![make_io("x")],
            output: vec![make_io("y")],
        }),
        opset_import: vec![OpsetImport { version: 13 }],
    }
    .encode_to_vec()
}

/// Builds a session targeting an external plugin EP, transparently reusing or populating a
/// content-addressed EPContext binary cache when `ep_spec.ep_context_cache_dir` is configured
/// (models using `StagedDir` external weights bypass this cache).
pub(crate) fn commit_with_external_ep(
    env: &Environment,
    payload: &StagedModelPayload,
    ep_spec: &ExternalEpSpec,
    options: &LoadOptions,
) -> Result<Session, EngineError> {
    let normalized_opts = merge_ep_options(&ep_spec.ep_name, &ep_spec.options, &options.ep_options);
    let opt_pairs = format_ep_device_options(&ep_spec.ep_name, &normalized_opts);

    if let (Some(cache_dir), StagedModelPayload::InMemory(bytes)) =
        (&ep_spec.ep_context_cache_dir, payload)
    {
        let key = compute_ep_context_key(bytes, ep_spec, &normalized_opts);
        let (final_ctx, tmp_ctx) = ep_context_cache_paths(cache_dir, &key);
        if final_ctx.is_file() {
            match build_external_ep_session_builder(env, ep_spec, &opt_pairs, None).and_then(
                |mut b| {
                    b.commit_from_file(&final_ctx).map_err(|err| {
                        EngineError::Runtime(format!("commit cached EPContext: {err}"))
                    })
                },
            ) {
                Ok(session) => {
                    log::info!(
                        "loaded cached EPContext for {} from {}",
                        ep_spec.id,
                        final_ctx.display()
                    );
                    return Ok(session);
                }
                Err(err) => {
                    log::warn!(
                        "cached EPContext {} invalid ({err}); removing and recompiling",
                        final_ctx.display()
                    );
                    let _ = fs::remove_file(&final_ctx);
                }
            }
        }
        match fs::create_dir_all(cache_dir) {
            Ok(()) => {
                let compile_res =
                    build_external_ep_session_builder(env, ep_spec, &opt_pairs, Some(&tmp_ctx))
                        .and_then(|mut b| commit_payload(&mut b, payload));
                match compile_res {
                    Ok(session) => {
                        if tmp_ctx.is_file()
                            && let Err(err) = fs::rename(&tmp_ctx, &final_ctx)
                        {
                            log::warn!(
                                "EPContext rename {} -> {} failed ({err})",
                                tmp_ctx.display(),
                                final_ctx.display()
                            );
                            let _ = fs::remove_file(&tmp_ctx);
                        }
                        return Ok(session);
                    }
                    Err(err @ EngineError::Unavailable(_)) => {
                        let _ = fs::remove_file(&tmp_ctx);
                        return Err(err);
                    }
                    Err(err) => {
                        let _ = fs::remove_file(&tmp_ctx);
                        log::warn!(
                            "EPContext compilation failed for {} ({err}); retrying without cache",
                            ep_spec.id
                        );
                    }
                }
            }
            Err(err) => {
                log::warn!(
                    "EPContext cache dir {} unavailable ({err}); compiling without cache",
                    cache_dir.display()
                );
            }
        }
    }

    let mut builder = build_external_ep_session_builder(env, ep_spec, &opt_pairs, None)?;
    commit_payload(&mut builder, payload)
}

fn build_external_ep_session_builder(
    env: &Environment,
    ep_spec: &ExternalEpSpec,
    opt_pairs: &[(String, String)],
    ep_context_out: Option<&Path>,
) -> Result<ort::session::builder::SessionBuilder, EngineError> {
    let mut matching: Vec<_> = env
        .devices()
        .filter(|dev| {
            dev.ep()
                .is_ok_and(|name| name.eq_ignore_ascii_case(&ep_spec.ep_name))
        })
        .collect();
    if matching.is_empty() {
        return Err(EngineError::Unavailable(format!(
            "no ORT devices advertised for EP {}",
            ep_spec.ep_name
        )));
    }
    // Prefer a single NPU device (avoids QNN CPU device selection and avoids ort's per-device
    // option duplication inside `with_devices`).
    let selected = if let Some(pos) = matching
        .iter()
        .position(|d| d.hardware_device().ty() == DeviceType::NPU)
    {
        matching.swap_remove(pos)
    } else {
        matching.swap_remove(0)
    };

    let mut builder = Session::builder(env)
        .map_err(|err| EngineError::Runtime(format!("Session::builder: {err}")))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|err| EngineError::Runtime(format!("with_optimization_level: {err}")))?;

    if let Some(ctx_path) = ep_context_out {
        builder = builder
            .with_config_entry("ep.context_enable", "1")
            .map_err(|err| EngineError::Runtime(format!("ep.context_enable: {err}")))?
            .with_config_entry("ep.context_embed_mode", "1")
            .map_err(|err| EngineError::Runtime(format!("ep.context_embed_mode: {err}")))?
            .with_config_entry("ep.context_file_path", ctx_path.to_string_lossy().as_ref())
            .map_err(|err| EngineError::Runtime(format!("ep.context_file_path: {err}")))?;
    }

    builder
        .with_devices(
            [selected],
            if opt_pairs.is_empty() {
                None
            } else {
                Some(opt_pairs)
            },
        )
        .map_err(|err| EngineError::Runtime(format!("with_devices({}): {err}", ep_spec.ep_name)))
}

fn hash_str(hasher: &mut Xxh3, s: &str) {
    hasher.update(&(s.len() as u64).to_le_bytes());
    hasher.update(s.as_bytes());
}

fn hash_sorted_map(hasher: &mut Xxh3, map: &HashMap<String, String>) {
    let mut pairs: Vec<(&str, &str)> = map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    pairs.sort_unstable();
    hasher.update(&(pairs.len() as u64).to_le_bytes());
    for (k, v) in pairs {
        hash_str(hasher, k);
        hash_str(hasher, v);
    }
}

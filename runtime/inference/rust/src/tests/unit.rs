//! Unit tests for shm validation, pbtxt config parsing, backend routing, and repo security.

use std::{
    collections::HashMap,
    fs::{self, File},
    os::unix::fs::symlink,
};

#[cfg(any(target_os = "linux", target_os = "android"))]
use super::create_test_shm_file;
use super::{ShortTempDir, write_mock_model};
#[cfg(any(target_os = "linux", target_os = "android"))]
use crate::shm::ShmRegion;
use prost::Message;

use crate::{
    backend::{ExternalEpSpec, LoadOptions, resolve_backend_preference},
    ep_cache::{
        compute_ep_context_key, format_ep_device_options, merge_ep_options, minimal_probe_onnx,
        onnx_probe_proto,
    },
    proto::parse_model_config_pbtxt,
    repo::{RepoError, StagedModelPayload, stage_model_from_repo},
    shm::{normalize_shm_key, validate_no_shm_overlap},
};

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
fn shm_overlap_rejects_aliased_key_conflict() {
    assert!(validate_no_shm_overlap(&[("same", 0, 16, false), ("same", 16, 16, true)]).is_ok());
    assert!(validate_no_shm_overlap(&[("same", 0, 16, false), ("same", 0, 16, false)]).is_ok());
    assert!(validate_no_shm_overlap(&[("same", 0, 16, false), ("same", 8, 16, true)]).is_err());
}

#[test]
fn pbtxt_config_parses_and_routes_backend_preference() {
    let cpu_cfg = parse_model_config_pbtxt(
        r#"
        name: "mobilenetv2"
        platform: "onnxruntime_onnx"
        max_batch_size: 0
        input [{ name: "input" data_type: TYPE_FP32 dims: [1, 3, 224, 224] }]
        output [{ name: "output" data_type: TYPE_FP32 dims: [1, 1000] }]
        instance_group [{ count: 1 kind: KIND_CPU }]
        "#,
    )
    .expect("parse cpu pbtxt");
    assert_eq!(cpu_cfg.name, "mobilenetv2");
    assert_eq!(cpu_cfg.input[0].dims, vec![1, 3, 224, 224]);
    assert_eq!(cpu_cfg.output[0].dims, vec![1, 1000]);
    assert_eq!(
        resolve_backend_preference(&LoadOptions::default(), Some(&cpu_cfg)),
        "cpu"
    );

    // Explicit load option takes precedence over config.pbtxt.
    let explicit = LoadOptions {
        backend: "nnapi".to_owned(),
        ..Default::default()
    };
    assert_eq!(
        resolve_backend_preference(&explicit, Some(&cpu_cfg)),
        "nnapi"
    );

    // config.pbtxt parameters["backend"] overrides instance_group.
    let param_cfg = parse_model_config_pbtxt(
        r#"
        name: "custom"
        parameters: { key: "backend" value: { string_value: "xnnpack" } }
        "#,
    )
    .expect("parse param pbtxt");
    assert_eq!(
        resolve_backend_preference(&LoadOptions::default(), Some(&param_cfg)),
        "xnnpack"
    );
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
    let model_file = write_mock_model(&models, "safe", "01", 3.5);
    let staged = stage_model_from_repo(&models, &staging, "c1", "safe").expect("stage safe model");
    assert_eq!(staged.version, "01");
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
    assert_eq!(region.read_copy(0, 16).unwrap().len(), 16);
}

#[test]
fn external_ep_option_prefixing_and_ep_context_cache_key() {
    let mut defaults = HashMap::new();
    defaults.insert("backend_path".to_owned(), "/data/libQnnHtp.so".to_owned());
    defaults.insert("htp_performance_mode".to_owned(), "burst".to_owned());

    let mut overrides = HashMap::new();
    // Prefixed override must replace default without producing duplicate keys.
    overrides.insert(
        "QNNExecutionProvider.htp_performance_mode".to_owned(),
        "balanced".to_owned(),
    );
    // Built-in NNAPI and foreign EP options must be dropped.
    overrides.insert("nnapi_use_fp16".to_owned(), "true".to_owned());
    overrides.insert(
        "NeuroPilotExecutionProvider.NEURON_FLAG_USE_FP16".to_owned(),
        "1".to_owned(),
    );

    let merged = merge_ep_options("QNNExecutionProvider", &defaults, &overrides);
    let formatted = format_ep_device_options("QNNExecutionProvider", &merged);
    assert_eq!(
        formatted,
        vec![
            (
                "QNNExecutionProvider.backend_path".to_owned(),
                "/data/libQnnHtp.so".to_owned()
            ),
            (
                "QNNExecutionProvider.htp_performance_mode".to_owned(),
                "balanced".to_owned()
            ),
        ]
    );

    let spec = ExternalEpSpec {
        id: "qnn".to_owned(),
        ep_name: "QNNExecutionProvider".to_owned(),
        library_path: "/data/libonnxruntime_providers_qnn.so".to_owned(),
        priority: 100,
        options: defaults,
        ep_context_cache_dir: None,
    };
    let k1 = compute_ep_context_key(b"model-v1", &spec, &merged);
    let k2 = compute_ep_context_key(b"model-v1", &spec, &merged);
    let k3 = compute_ep_context_key(b"model-v2", &spec, &merged);
    assert_eq!(k1.len(), 32);
    assert_eq!(k1, k2);
    assert_ne!(k1, k3);

    let probe = minimal_probe_onnx();
    assert_eq!(probe, minimal_probe_onnx());
    let decoded = onnx_probe_proto::Model::decode(probe.as_slice()).expect("decode probe ONNX");
    assert_eq!(decoded.ir_version, 7);
    assert_eq!(decoded.opset_import.len(), 1);
    assert_eq!(decoded.opset_import[0].version, 13);
    let graph = decoded.graph.expect("probe graph");
    let ops: Vec<&str> = graph.node.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(
        ops,
        vec![
            "DequantizeLinear",
            "DequantizeLinear",
            "MatMul",
            "QuantizeLinear"
        ]
    );
    assert_eq!(graph.input.len(), 1);
    assert_eq!(graph.output.len(), 1);
    let in_tt = graph.input[0]
        .value_type
        .as_ref()
        .and_then(|v| v.tensor_type.as_ref())
        .expect("input tensor_type");
    assert_eq!(in_tt.elem_type, 2); // TensorProto::UINT8
    let in_dims: Vec<i64> = in_tt
        .shape
        .as_ref()
        .expect("input shape")
        .dim
        .iter()
        .map(|d| d.dim_value)
        .collect();
    assert_eq!(in_dims, vec![1, 4]);
    let w_init = graph
        .initializer
        .iter()
        .find(|t| t.name == "w")
        .expect("weight initializer");
    assert_eq!(w_init.dims, vec![4, 4]);
    assert_eq!(w_init.data_type, 2);
    assert_eq!(w_init.raw_data.len(), 16);
    assert_eq!(graph.initializer.len(), 7);
}

//! End-to-end gRPC + bidirectional P2P D-Bus integration tests.

use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    sync::{Arc, Barrier, atomic::Ordering},
    time::Duration,
};

use super::{
    ConcurrencyTracker, FakeSentryShm, MockEngine, OutputPathStats, ShortTempDir, connect_grpc_uds,
    decode_f32s, encode_f32s, new_client_rt, probe_h2_uds_authority, shm_params,
    shm_params_with_offset, write_mock_model, write_model_config,
};
use crate::{
    proto::inference::{
        InferTensorContents, ModelConfigRequest, ModelInferRequest, ModelMetadataRequest,
        ModelReadyRequest, ModelRepositoryParameter, RepositoryIndexRequest,
        RepositoryModelLoadRequest, RepositoryModelUnloadRequest, ServerLiveRequest,
        ServerMetadataRequest, ServerReadyRequest, SystemSharedMemoryRegisterRequest,
        SystemSharedMemoryStatusRequest, SystemSharedMemoryUnregisterRequest,
        model_infer_request::{InferInputTensor, InferRequestedOutputTensor},
        model_repository_parameter,
    },
    server::InferenceServer,
};

#[test]
fn duplicate_bind_container_preserves_live_dbus_and_grpc_sockets() {
    let tmp = ShortTempDir::new("dupbind");
    let models = tmp.path().join("m");
    let staging = tmp.path().join("st");
    let sock = tmp.path().join("g.sock");
    let dbus = tmp.path().join("d.sock");
    write_mock_model(&models, "demo", "1", 2.0);

    let server = InferenceServer::start(Arc::new(MockEngine::with_delay(Duration::ZERO)))
        .expect("start server");

    // Cold start binds once via surviving-dir scan, then again via onSingletonReady.
    server
        .bind_container(
            "aaaa1111aaaa1111".to_owned(),
            sock.clone(),
            dbus.clone(),
            models.clone(),
            staging.clone(),
        )
        .expect("first bind");
    server
        .bind_container(
            "aaaa1111aaaa1111".to_owned(),
            sock.clone(),
            dbus.clone(),
            models,
            staging,
        )
        .expect("idempotent second bind");
    assert!(dbus.exists(), "second bind must not unlink live dbus.sock");
    assert!(sock.exists(), "second bind must not unlink live grpc.sock");

    new_client_rt().block_on(async {
        let sentry = FakeSentryShm::new();
        let _conn = sentry.connect_and_attach(&dbus).await;
        let _in = sentry.insert_memfd("mb_in", &[0u8; 16]);

        let mut client = connect_grpc_uds(sock).await;
        assert!(
            client
                .server_live(ServerLiveRequest {})
                .await
                .unwrap()
                .into_inner()
                .live
        );
        client
            .system_shared_memory_register(SystemSharedMemoryRegisterRequest {
                name: "in_reg".to_owned(),
                key: "/mb_in".to_owned(),
                offset: 0,
                byte_size: 16,
            })
            .await
            .expect("shm register over preserved dbus.sock");
    });
    server.shutdown();
}

#[test]
fn dual_container_isolation_and_metadata_rpcs() {
    let tmp = ShortTempDir::new("iso");
    let models_a = tmp.path().join("ma");
    let models_b = tmp.path().join("mb");
    let staging = tmp.path().join("st");
    let sock_a = tmp.path().join("a.sock");
    let dbus_a = tmp.path().join("a.dbus");
    let sock_b = tmp.path().join("b.sock");
    let dbus_b = tmp.path().join("b.dbus");
    write_mock_model(&models_a, "demo", "1", 2.0);
    write_mock_model(&models_b, "demo", "1", 10.0);

    let server = InferenceServer::start(Arc::new(MockEngine::with_delay(Duration::ZERO)))
        .expect("start server");
    assert!(server.is_idle());
    server
        .bind_container(
            "aaaa1111aaaa1111".to_owned(),
            sock_a.clone(),
            dbus_a,
            models_a,
            staging.clone(),
        )
        .expect("bind A");
    server
        .bind_container(
            "bbbb2222bbbb2222".to_owned(),
            sock_b.clone(),
            dbus_b,
            models_b,
            staging,
        )
        .expect("bind B");
    assert!(!server.is_idle());

    new_client_rt().block_on(async {
        let mut client_a = connect_grpc_uds(sock_a).await;
        let mut client_b = connect_grpc_uds(sock_b).await;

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

        let mut params = HashMap::new();
        params.insert(
            "backend".to_owned(),
            ModelRepositoryParameter {
                parameter_choice: Some(model_repository_parameter::ParameterChoice::StringParam(
                    "auto".to_owned(),
                )),
            },
        );
        for client in [&mut client_a, &mut client_b] {
            client
                .repository_model_load(RepositoryModelLoadRequest {
                    repository_name: String::new(),
                    model_name: "demo".to_owned(),
                    parameters: params.clone(),
                })
                .await
                .expect("load model");
        }

        assert!(
            client_a
                .model_ready(ModelReadyRequest {
                    name: "demo".to_owned(),
                    version: String::new(),
                })
                .await
                .unwrap()
                .into_inner()
                .ready
        );
        assert_eq!(
            client_a
                .model_metadata(ModelMetadataRequest {
                    name: "demo".to_owned(),
                    version: String::new(),
                })
                .await
                .unwrap()
                .into_inner()
                .platform,
            "onnxruntime_onnx"
        );
        assert_eq!(
            client_a
                .model_config(ModelConfigRequest {
                    name: "demo".to_owned(),
                    version: String::new(),
                })
                .await
                .unwrap()
                .into_inner()
                .config
                .unwrap()
                .name,
            "demo"
        );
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

        let raw_in = encode_f32s(&[1.0, 2.0, 3.0, 4.0]);
        let req = ModelInferRequest {
            model_name: "demo".to_owned(),
            id: "r1".to_owned(),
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
        };
        let resp_a = client_a
            .model_infer(req.clone())
            .await
            .unwrap()
            .into_inner();
        let resp_b = client_b.model_infer(req).await.unwrap().into_inner();
        assert_eq!(
            decode_f32s(&resp_a.raw_output_contents[0]),
            vec![2.0, 4.0, 6.0, 8.0]
        );
        assert_eq!(
            decode_f32s(&resp_b.raw_output_contents[0]),
            vec![10.0, 20.0, 30.0, 40.0]
        );

        // Reject typed InferTensorContents with UNIMPLEMENTED.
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
            .expect_err("typed contents must fail");
        assert_eq!(typed_err.code(), tonic::Code::Unimplemented);
    });

    server.unbind_container("aaaa1111aaaa1111");
    assert!(!server.is_idle());
    server.unbind_container("bbbb2222bbbb2222");
    assert!(server.is_idle());
    server.shutdown();
}

#[test]
fn shm_bidirectional_dbus_overlap_and_hot_reload() {
    let tmp = ShortTempDir::new("shmhot");
    let models = tmp.path().join("m");
    let staging = tmp.path().join("st");
    let sock = tmp.path().join("g.sock");
    let dbus = tmp.path().join("d.sock");
    write_mock_model(&models, "demo", "1", 2.0);

    let server =
        InferenceServer::start(Arc::new(MockEngine::with_delay(Duration::from_millis(25))))
            .expect("start server");
    server
        .bind_container(
            "cccc3333cccc3333".to_owned(),
            sock.clone(),
            dbus.clone(),
            models.clone(),
            staging,
        )
        .expect("bind");

    new_client_rt().block_on(async {
        let sentry = FakeSentryShm::new();
        let _conn = sentry.connect_and_attach(&dbus).await;
        let raw_in = encode_f32s(&[1.0, 2.0, 3.0, 4.0]);
        let _guest_in = sentry.insert_memfd("mb_in", &raw_in);
        let mut guest_out = sentry.insert_memfd("mb_out", &[0u8; 16]);

        let mut client = connect_grpc_uds(sock).await;
        client
            .repository_model_load(RepositoryModelLoadRequest {
                model_name: "demo".to_owned(),
                ..Default::default()
            })
            .await
            .expect("load v1");

        // byte_size == 0 must fail with INVALID_ARGUMENT.
        let zero_err = client
            .system_shared_memory_register(SystemSharedMemoryRegisterRequest {
                name: "bad".to_owned(),
                key: "/mb_in".to_owned(),
                offset: 0,
                byte_size: 0,
            })
            .await
            .expect_err("byte_size == 0 rejected");
        assert_eq!(zero_err.code(), tonic::Code::InvalidArgument);

        for (reg, key) in [
            ("in_reg", "/mb_in"),
            ("in_alias", "mb_in"),
            ("out_reg", "/mb_out"),
        ] {
            client
                .system_shared_memory_register(SystemSharedMemoryRegisterRequest {
                    name: reg.to_owned(),
                    key: key.to_owned(),
                    offset: 0,
                    byte_size: 16,
                })
                .await
                .expect("register shm");
        }
        assert_eq!(
            client
                .system_shared_memory_status(SystemSharedMemoryStatusRequest::default())
                .await
                .unwrap()
                .into_inner()
                .regions
                .len(),
            3
        );

        // Aliased regions pointing to the same `/dev/shm/mb_in` must reject overlapping output.
        let alias_err = client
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
                    parameters: shm_params("in_alias", 16),
                }],
                ..Default::default()
            })
            .await
            .expect_err("aliased shm overlap must be rejected");
        assert_eq!(alias_err.code(), tonic::Code::InvalidArgument);

        // Valid shm -> shm inference leaves raw_output_contents empty and writes output memfd.
        let shm_resp = client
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
        guest_out.seek(SeekFrom::Start(0)).unwrap();
        guest_out.read_exact(&mut out_buf).unwrap();
        assert_eq!(decode_f32s(&out_buf), vec![2.0, 4.0, 6.0, 8.0]);

        // Concurrent hot-reload + in-flight inference must both succeed without UAF.
        write_mock_model(&models, "demo", "2", 5.0);
        let mut c_infer = client.clone();
        let infer_task = tokio::spawn(async move {
            c_infer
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
        let mut c_reload = client.clone();
        let reload_task = tokio::spawn(async move {
            c_reload
                .repository_model_load(RepositoryModelLoadRequest {
                    model_name: "demo".to_owned(),
                    ..Default::default()
                })
                .await
        });
        let (infer_res, reload_res) = tokio::join!(infer_task, reload_task);
        assert!(infer_res.unwrap().is_ok());
        assert!(reload_res.unwrap().is_ok());

        let resp_v2 = client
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
        assert_eq!(
            decode_f32s(&resp_v2.raw_output_contents[0]),
            vec![5.0, 10.0, 15.0, 20.0]
        );

        client
            .system_shared_memory_unregister(SystemSharedMemoryUnregisterRequest::default())
            .await
            .expect("unregister all");
        client
            .repository_model_unload(RepositoryModelUnloadRequest {
                model_name: "demo".to_owned(),
                ..Default::default()
            })
            .await
            .expect("unload");
    });
    server.shutdown();
}

#[test]
fn grpc_uds_percent_encoded_authority_accepted_and_invalid_rejected() {
    let dir = ShortTempDir::new("h2auth");
    let grpc_sock = dir.path().join("grpc.sock");
    let dbus_sock = dir.path().join("dbus.sock");
    let models = dir.path().join("models");
    let staging = dir.path().join("staging");
    std::fs::create_dir_all(&models).unwrap();

    let server = InferenceServer::start(Arc::new(MockEngine::with_delay(Duration::ZERO)))
        .expect("start server");
    server
        .bind_container(
            "c_auth".to_owned(),
            grpc_sock.clone(),
            dbus_sock,
            models,
            staging,
        )
        .expect("bind");

    let rt = new_client_rt();
    rt.block_on(async {
        for ok_auth in [
            "mnt%2Fasl%2Frun%2Finference%2Fgrpc.sock",
            "%2Fmnt%2Fasl%2Frun%2Finference%2Fgrpc.sock",
        ] {
            assert_eq!(
                probe_h2_uds_authority(&grpc_sock, ok_auth).await,
                0x01,
                "expected HEADERS (not RST_STREAM) for RFC 3986 pct-encoded authority {ok_auth:?}"
            );
        }
        for bad_auth in [
            "unix:///mnt/asl/run/inference/grpc.sock",
            "/mnt/asl/run/inference/grpc.sock",
            "bad%ZZhost",
            "bad%2",
            "localhost:80%2F",
            "[fe80::1]%20",
            "mnt%2Fgrpc.sock?q=1",
        ] {
            assert_eq!(
                probe_h2_uds_authority(&grpc_sock, bad_auth).await,
                0x03,
                "expected RST_STREAM for malformed authority {bad_auth:?}"
            );
        }
    });
    server.shutdown();
}

#[test]
fn shm_output_zero_copy_dynamic_unaligned_and_mixed_raw_paths() {
    let tmp = ShortTempDir::new("shmpaths");
    let models = tmp.path().join("m");
    let staging = tmp.path().join("st");
    let sock = tmp.path().join("g.sock");
    let dbus = tmp.path().join("d.sock");

    // Static multi-output model (for aligned zero-copy, unaligned fallback, and mixed shm+raw).
    write_mock_model(&models, "static_multi", "1", 2.0);
    write_model_config(
        &models,
        "static_multi",
        r#"
        name: "static_multi"
        input [{ name: "input" data_type: TYPE_FP32 dims: [1, 4] }]
        output [
            { name: "output" data_type: TYPE_FP32 dims: [1, 4] },
            { name: "aux" data_type: TYPE_FP32 dims: [1, 4] }
        ]
        "#,
    );

    // Dynamic-shape output model (must take single-copy direct fallback).
    write_mock_model(&models, "dynamic_model", "1", 4.0);
    write_model_config(
        &models,
        "dynamic_model",
        r#"
        name: "dynamic_model"
        input [{ name: "input" data_type: TYPE_FP32 dims: [-1, 4] }]
        output [{ name: "output" data_type: TYPE_FP32 dims: [-1, 4] }]
        "#,
    );

    let stats = Arc::new(OutputPathStats::default());
    let server = InferenceServer::start(Arc::new(MockEngine {
        delay: Duration::ZERO,
        output_stats: Some(Arc::clone(&stats)),
        concurrency: None,
    }))
    .expect("start server");
    server
        .bind_container(
            "eeee6666eeee6666".to_owned(),
            sock.clone(),
            dbus.clone(),
            models,
            staging,
        )
        .expect("bind");

    new_client_rt().block_on(async {
        let sentry = FakeSentryShm::new();
        let _conn = sentry.connect_and_attach(&dbus).await;
        let _in4 = sentry.insert_memfd("in4", &encode_f32s(&[1.0, 2.0, 3.0, 4.0]));
        let _in8 = sentry.insert_memfd(
            "in8",
            &encode_f32s(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]),
        );
        let mut out_buf_file = sentry.insert_memfd("out_buf", &[0xEEu8; 64]);

        let mut client = connect_grpc_uds(sock).await;
        for name in ["static_multi", "dynamic_model"] {
            client
                .repository_model_load(RepositoryModelLoadRequest {
                    model_name: name.to_owned(),
                    ..Default::default()
                })
                .await
                .expect("load model");
        }
        for (reg, key, sz) in [
            ("in4", "/in4", 16),
            ("in8", "/in8", 32),
            ("out", "/out_buf", 64),
        ] {
            client
                .system_shared_memory_register(SystemSharedMemoryRegisterRequest {
                    name: reg.to_owned(),
                    key: key.to_owned(),
                    offset: 0,
                    byte_size: sz,
                })
                .await
                .expect("register shm");
        }

        // 1. Static aligned shm output -> zero-copy path; second output -> raw gRPC output.
        let mixed_resp = client
            .model_infer(ModelInferRequest {
                model_name: "static_multi".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![1, 4],
                    parameters: shm_params("in4", 16),
                    contents: None,
                }],
                outputs: vec![
                    InferRequestedOutputTensor {
                        name: "output".to_owned(),
                        parameters: shm_params_with_offset("out", 0, 16),
                    },
                    InferRequestedOutputTensor {
                        name: "aux".to_owned(),
                        parameters: HashMap::new(),
                    },
                ],
                ..Default::default()
            })
            .await
            .expect("mixed shm+raw infer")
            .into_inner();
        assert_eq!(stats.zero_copy_writes.load(Ordering::Relaxed), 1);
        assert_eq!(stats.direct_copy_writes.load(Ordering::Relaxed), 0);
        assert_eq!(stats.raw_writes.load(Ordering::Relaxed), 1);
        assert_eq!(mixed_resp.raw_output_contents.len(), 2);
        assert!(mixed_resp.raw_output_contents[0].is_empty());
        assert_eq!(
            decode_f32s(&mixed_resp.raw_output_contents[1]),
            vec![3.0, 6.0, 9.0, 12.0]
        );
        let mut raw = [0u8; 64];
        out_buf_file.seek(SeekFrom::Start(0)).unwrap();
        out_buf_file.read_exact(&mut raw).unwrap();
        assert_eq!(decode_f32s(&raw[..16]), vec![2.0, 4.0, 6.0, 8.0]);

        // 2. Static FP32 output at unaligned offset (2 % 4 != 0) -> single-copy fallback path.
        let unaligned_resp = client
            .model_infer(ModelInferRequest {
                model_name: "static_multi".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![1, 4],
                    parameters: shm_params("in4", 16),
                    contents: None,
                }],
                outputs: vec![InferRequestedOutputTensor {
                    name: "output".to_owned(),
                    parameters: shm_params_with_offset("out", 18, 16),
                }],
                ..Default::default()
            })
            .await
            .expect("unaligned shm infer")
            .into_inner();
        assert!(unaligned_resp.raw_output_contents.is_empty());
        assert_eq!(stats.zero_copy_writes.load(Ordering::Relaxed), 1);
        assert_eq!(stats.direct_copy_writes.load(Ordering::Relaxed), 1);
        out_buf_file.seek(SeekFrom::Start(0)).unwrap();
        out_buf_file.read_exact(&mut raw).unwrap();
        assert_eq!(&raw[16..18], &[0xEE, 0xEE]);
        assert_eq!(decode_f32s(&raw[18..34]), vec![2.0, 4.0, 6.0, 8.0]);

        // 3. Dynamic-shape model at aligned offset -> single-copy fallback path, [2, 4] = 32 B.
        let dyn_resp = client
            .model_infer(ModelInferRequest {
                model_name: "dynamic_model".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![2, 4],
                    parameters: shm_params("in8", 32),
                    contents: None,
                }],
                outputs: vec![InferRequestedOutputTensor {
                    name: "output".to_owned(),
                    parameters: shm_params_with_offset("out", 32, 32),
                }],
                ..Default::default()
            })
            .await
            .expect("dynamic shm infer")
            .into_inner();
        assert!(dyn_resp.raw_output_contents.is_empty());
        assert_eq!(dyn_resp.outputs[0].shape, vec![2, 4]);
        assert_eq!(stats.direct_copy_writes.load(Ordering::Relaxed), 2);
        out_buf_file.seek(SeekFrom::Start(0)).unwrap();
        out_buf_file.read_exact(&mut raw).unwrap();
        assert_eq!(
            decode_f32s(&raw[32..64]),
            vec![4.0, 8.0, 12.0, 16.0, 20.0, 24.0, 28.0, 32.0]
        );

        // 4. Dynamic output exceeding shared_memory_byte_size fails without mutating shm.
        let overflow_err = client
            .model_infer(ModelInferRequest {
                model_name: "dynamic_model".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![2, 4],
                    parameters: shm_params("in8", 32),
                    contents: None,
                }],
                outputs: vec![InferRequestedOutputTensor {
                    name: "output".to_owned(),
                    parameters: shm_params_with_offset("out", 0, 16),
                }],
                ..Default::default()
            })
            .await
            .expect_err("dynamic shm overflow rejected");
        assert_eq!(overflow_err.code(), tonic::Code::InvalidArgument);
        out_buf_file.seek(SeekFrom::Start(0)).unwrap();
        out_buf_file.read_exact(&mut raw).unwrap();
        assert_eq!(decode_f32s(&raw[..16]), vec![2.0, 4.0, 6.0, 8.0]);

        // 5. Duplicate requested output names are rejected upfront.
        let dup_err = client
            .model_infer(ModelInferRequest {
                model_name: "static_multi".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![1, 4],
                    parameters: shm_params("in4", 16),
                    contents: None,
                }],
                outputs: vec![
                    InferRequestedOutputTensor {
                        name: "output".to_owned(),
                        parameters: HashMap::new(),
                    },
                    InferRequestedOutputTensor {
                        name: "output".to_owned(),
                        parameters: HashMap::new(),
                    },
                ],
                ..Default::default()
            })
            .await
            .expect_err("duplicate requested output rejected");
        assert_eq!(dup_err.code(), tonic::Code::InvalidArgument);
    });
    server.shutdown();
}

#[test]
fn instance_group_count_enables_parallel_inference() {
    let tmp = ShortTempDir::new("poolpar");
    let models = tmp.path().join("m");
    let staging = tmp.path().join("st");
    let sock = tmp.path().join("g.sock");
    let dbus = tmp.path().join("d.sock");

    write_mock_model(&models, "parallel3", "1", 3.0);
    write_model_config(
        &models,
        "parallel3",
        r#"
        name: "parallel3"
        input [{ name: "input" data_type: TYPE_FP32 dims: [1, 4] }]
        output [{ name: "output" data_type: TYPE_FP32 dims: [1, 4] }]
        instance_group [{ count: 3 kind: KIND_CPU }]
        "#,
    );

    let tracker = ConcurrencyTracker::new(Some(Arc::new(Barrier::new(3))));
    let server = InferenceServer::start(Arc::new(MockEngine {
        delay: Duration::ZERO,
        output_stats: None,
        concurrency: Some(Arc::clone(&tracker)),
    }))
    .expect("start server");
    server
        .bind_container(
            "ffff7777ffff7777".to_owned(),
            sock.clone(),
            dbus,
            models,
            staging,
        )
        .expect("bind");

    new_client_rt().block_on(async {
        let mut client = connect_grpc_uds(sock).await;
        client
            .repository_model_load(RepositoryModelLoadRequest {
                model_name: "parallel3".to_owned(),
                ..Default::default()
            })
            .await
            .expect("load parallel3");

        // All 3 concurrent RPCs must enter the 3-way barrier simultaneously, proving
        // `instance_group.count = 3` executes across 3 independent pooled sessions in parallel.
        let mut tasks = Vec::new();
        for i in 1..=3 {
            let mut c = client.clone();
            let base = i as f32;
            tasks.push(tokio::spawn(async move {
                c.model_infer(ModelInferRequest {
                    model_name: "parallel3".to_owned(),
                    id: format!("p{i}"),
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
                    raw_input_contents: vec![encode_f32s(&[
                        base,
                        base + 1.0,
                        base + 2.0,
                        base + 3.0,
                    ])],
                    ..Default::default()
                })
                .await
                .expect("parallel infer")
                .into_inner()
            }));
        }
        for (i, task) in tasks.into_iter().enumerate() {
            let resp = task.await.unwrap();
            let base = (i + 1) as f32;
            assert_eq!(
                decode_f32s(&resp.raw_output_contents[0]),
                vec![
                    base * 3.0,
                    (base + 1.0) * 3.0,
                    (base + 2.0) * 3.0,
                    (base + 3.0) * 3.0
                ]
            );
        }
        assert_eq!(tracker.peak.load(Ordering::Acquire), 3);
    });
    server.shutdown();
}

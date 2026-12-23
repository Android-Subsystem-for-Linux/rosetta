//! End-to-end tests for bidirectional streaming `ModelStreamInfer`.

use std::{
    io::{Read, Seek, SeekFrom},
    sync::Arc,
    time::Duration,
};

use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use super::{
    FakeSentryShm, MockEngine, ShortTempDir, connect_grpc_uds, decode_f32s, encode_f32s,
    new_client_rt, shm_params, write_mock_model,
};
use crate::{
    proto::inference::{
        ModelInferRequest, RepositoryModelLoadRequest, SystemSharedMemoryRegisterRequest,
        model_infer_request::{InferInputTensor, InferRequestedOutputTensor},
    },
    server::InferenceServer,
};

fn raw_infer_request(model: &str, id: &str, raw_bytes: Vec<u8>) -> ModelInferRequest {
    ModelInferRequest {
        model_name: model.to_owned(),
        id: id.to_owned(),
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
        raw_input_contents: vec![raw_bytes],
        ..Default::default()
    }
}

#[test]
fn model_stream_infer_multi_frame_and_error_recovery() {
    let tmp = ShortTempDir::new("stream");
    let models = tmp.path().join("m");
    let staging = tmp.path().join("st");
    let sock = tmp.path().join("g.sock");
    let dbus = tmp.path().join("d.sock");
    write_mock_model(&models, "demo", "1", 2.0);

    let server = InferenceServer::start(Arc::new(MockEngine {
        delay: Duration::ZERO,
    }))
    .expect("start server");
    server
        .bind_container(
            "dddd4444dddd4444".to_owned(),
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
                model_name: "demo".to_owned(),
                ..Default::default()
            })
            .await
            .expect("load model");

        let (req_tx, req_rx) = mpsc::channel(8);
        let mut resp_stream = client
            .model_stream_infer(ReceiverStream::new(req_rx))
            .await
            .expect("open ModelStreamInfer")
            .into_inner();

        req_tx
            .send(raw_infer_request(
                "demo",
                "f1",
                encode_f32s(&[1.0, 2.0, 3.0, 4.0]),
            ))
            .await
            .unwrap();
        let r1 = resp_stream.message().await.unwrap().expect("frame 1");
        assert!(r1.error_message.is_empty());
        let inf1 = r1.infer_response.expect("infer_response 1");
        assert_eq!(
            (
                inf1.id.as_str(),
                inf1.model_name.as_str(),
                inf1.model_version.as_str()
            ),
            ("f1", "demo", "1")
        );
        assert_eq!(
            decode_f32s(&inf1.raw_output_contents[0]),
            vec![2.0, 4.0, 6.0, 8.0]
        );

        // Missing model and invalid byte size report in-band error_message without closing stream.
        for (model, id, bytes) in [
            ("missing", "f2-missing", encode_f32s(&[1.0, 2.0, 3.0, 4.0])),
            ("demo", "f3-bad-len", vec![0u8; 4]),
        ] {
            req_tx
                .send(raw_infer_request(model, id, bytes))
                .await
                .unwrap();
            let err_frame = resp_stream.message().await.unwrap().expect("error frame");
            assert!(!err_frame.error_message.is_empty());
            let meta = err_frame
                .infer_response
                .expect("error correlation metadata");
            assert_eq!((meta.id.as_str(), meta.model_name.as_str()), (id, model));
        }

        // Subsequent valid frame succeeds on the same stream.
        req_tx
            .send(raw_infer_request(
                "demo",
                "f4-recover",
                encode_f32s(&[5.0, 6.0, 7.0, 8.0]),
            ))
            .await
            .unwrap();
        let r4 = resp_stream.message().await.unwrap().expect("frame 4");
        assert!(r4.error_message.is_empty());
        let inf4 = r4.infer_response.expect("infer_response 4");
        assert_eq!(inf4.id, "f4-recover");
        assert_eq!(
            decode_f32s(&inf4.raw_output_contents[0]),
            vec![10.0, 12.0, 14.0, 16.0]
        );

        drop(req_tx);
        assert!(resp_stream.message().await.unwrap().is_none());
    });
    server.shutdown();
}

#[test]
fn model_stream_infer_zero_copy_shm() {
    let tmp = ShortTempDir::new("streamshm");
    let models = tmp.path().join("m");
    let staging = tmp.path().join("st");
    let sock = tmp.path().join("g.sock");
    let dbus = tmp.path().join("d.sock");
    write_mock_model(&models, "demo", "1", 2.0);

    let server = InferenceServer::start(Arc::new(MockEngine {
        delay: Duration::ZERO,
    }))
    .expect("start server");
    server
        .bind_container(
            "dddd4444dddd5555".to_owned(),
            sock.clone(),
            dbus.clone(),
            models,
            staging,
        )
        .expect("bind");

    new_client_rt().block_on(async {
        let sentry = FakeSentryShm::new();
        let _conn = sentry.connect_and_attach(&dbus).await;
        let _guest_in = sentry.insert_memfd("st_in", &encode_f32s(&[10.0, 20.0, 30.0, 40.0]));
        let mut guest_out = sentry.insert_memfd("st_out", &[0u8; 16]);

        let mut client = connect_grpc_uds(sock).await;
        client
            .repository_model_load(RepositoryModelLoadRequest {
                model_name: "demo".to_owned(),
                ..Default::default()
            })
            .await
            .expect("load model");
        for (reg, key) in [("st_in_reg", "/st_in"), ("st_out_reg", "/st_out")] {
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

        let (req_tx, req_rx) = mpsc::channel(4);
        let mut resp_stream = client
            .model_stream_infer(ReceiverStream::new(req_rx))
            .await
            .expect("open ModelStreamInfer")
            .into_inner();
        req_tx
            .send(ModelInferRequest {
                model_name: "demo".to_owned(),
                id: "f-shm".to_owned(),
                inputs: vec![InferInputTensor {
                    name: "input".to_owned(),
                    datatype: "FP32".to_owned(),
                    shape: vec![1, 4],
                    parameters: shm_params("st_in_reg", 16),
                    contents: None,
                }],
                outputs: vec![InferRequestedOutputTensor {
                    name: "output".to_owned(),
                    parameters: shm_params("st_out_reg", 16),
                }],
                ..Default::default()
            })
            .await
            .unwrap();
        let resp = resp_stream.message().await.unwrap().expect("shm frame");
        assert!(resp.error_message.is_empty());
        let inf = resp.infer_response.expect("infer_response shm");
        assert_eq!(inf.id, "f-shm");
        assert!(inf.raw_output_contents.is_empty());

        let mut out_buf = [0u8; 16];
        guest_out.seek(SeekFrom::Start(0)).unwrap();
        guest_out.read_exact(&mut out_buf).unwrap();
        assert_eq!(decode_f32s(&out_buf), vec![20.0, 40.0, 60.0, 80.0]);

        drop(req_tx);
        assert!(resp_stream.message().await.unwrap().is_none());
    });
    server.shutdown();
}

#[test]
fn model_stream_infer_empty_and_cancelled_streams_exit_cleanly() {
    let tmp = ShortTempDir::new("streamclose");
    let models = tmp.path().join("m");
    let staging = tmp.path().join("st");
    let sock = tmp.path().join("g.sock");
    let dbus = tmp.path().join("d.sock");
    write_mock_model(&models, "demo", "1", 3.0);

    let server = InferenceServer::start(Arc::new(MockEngine {
        delay: Duration::ZERO,
    }))
    .expect("start server");
    server
        .bind_container(
            "eeee5555eeee5555".to_owned(),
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
                model_name: "demo".to_owned(),
                ..Default::default()
            })
            .await
            .expect("load model");

        // Empty request stream closes with OK and zero responses.
        let mut empty_resp = client
            .model_stream_infer(tokio_stream::empty())
            .await
            .expect("empty stream")
            .into_inner();
        assert!(empty_resp.message().await.unwrap().is_none());

        // Client cancelling an active stream mid-flight must not stall unbind/shutdown.
        let (req_tx, req_rx) = mpsc::channel(4);
        let mut active_resp = client
            .model_stream_infer(ReceiverStream::new(req_rx))
            .await
            .expect("active stream")
            .into_inner();
        req_tx
            .send(raw_infer_request(
                "demo",
                "c1",
                encode_f32s(&[1.0, 2.0, 3.0, 4.0]),
            ))
            .await
            .unwrap();
        let first = active_resp.message().await.unwrap().expect("first frame");
        assert!(first.error_message.is_empty());
        drop(active_resp);
        drop(req_tx);
    });
    server.unbind_container("eeee5555eeee5555");
    assert!(server.is_idle());
    server.shutdown();
}

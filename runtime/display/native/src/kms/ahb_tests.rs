//! End-to-end host tests for `KmsServer` cross-process AHB import/export RPCs.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use asl_media::ahb_pool::{
    AhbBufferMeta, AhbFrameMeta, AhbLeaseRequest, AhbPoolReceiver, AhbPoolSender, AhbTransport,
};
use asl_media::seqpacket::{
    connect_seqpacket as connect_client, create_seqpacket_pair, create_stream_pair,
    recv_seqpacket_with_fds,
};
use rustix::pipe::pipe;
use zerocopy::{FromBytes, IntoBytes};

use crate::bridge::{
    AslComposeLayer, DisplayBackend, ExportedColorBufferAhb, FrameResult, ShmFdSource,
    ShmUploadError,
};
use crate::exported_ahb::ColorBufferAhbExporter;
use crate::imported_ahb::{EXTERNAL_AHB_ID_BASE, ImportedAhbStore, is_external_ahb_handle};
use crate::pixel::{DRM_FORMAT_ABGR8888, DRM_FORMAT_NV12, DmabufFormatSet, PixelRect};

use super::protocol::*;
use super::server::{KmsDisplayConfig, KmsEvents, KmsServer};
use super::tests::{
    RecordedEvents, TestDir, make_single_plane_commit, send_rpc_and_recv as send_rpc,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct MockHandle(u32);

struct MockTransport {
    width: u32,
    height: u32,
    format: u32,
}

impl AhbTransport for MockTransport {
    type Handle = MockHandle;

    fn describe(&self, _handle: &Self::Handle) -> AhbBufferMeta {
        AhbBufferMeta {
            width: self.width,
            height: self.height,
            format: self.format,
            usage: 0,
        }
    }

    fn send_handle(&self, side_fd: RawFd, handle: &Self::Handle) -> io::Result<()> {
        let bytes = handle.0.to_le_bytes();
        // SAFETY: `side_fd` is an open connected Unix stream socket.
        let rc = unsafe { libc::send(side_fd, bytes.as_ptr().cast(), bytes.len(), 0) };
        if rc == bytes.len() as isize {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn recv_handle(&self, side_fd: RawFd) -> io::Result<Self::Handle> {
        let mut bytes = [0u8; 4];
        let mut off = 0usize;
        while off < bytes.len() {
            // SAFETY: `side_fd` is an open connected Unix stream socket.
            let rc = unsafe {
                libc::recv(
                    side_fd,
                    bytes[off..].as_mut_ptr().cast(),
                    bytes.len() - off,
                    0,
                )
            };
            if rc <= 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
            }
            off += rc as usize;
        }
        Ok(MockHandle(u32::from_le_bytes(bytes)))
    }
}

struct AhbMockBackend {
    imported: Arc<ImportedAhbStore<MockTransport>>,
    exporter: Arc<ColorBufferAhbExporter<MockTransport>>,
    submitted_scenes: Mutex<Vec<Vec<u32>>>,
    on_frame_result: Arc<dyn Fn(FrameResult) + Send + Sync>,
}

impl DisplayBackend for AhbMockBackend {
    fn create_2d_buffer(&self, _: i32, _: i32, _: u32) -> Option<u32> {
        None
    }

    fn upload_2d_buffer(
        &self,
        _: u32,
        _: PixelRect,
        _: ShmFdSource<'_>,
    ) -> Result<(), ShmUploadError> {
        Ok(())
    }

    fn open_color_buffer(&self, cb_handle: u32) -> bool {
        if is_external_ahb_handle(cb_handle) {
            self.imported.inc_ref(cb_handle)
        } else {
            true
        }
    }

    fn close_color_buffer(&self, cb_handle: u32) {
        if is_external_ahb_handle(cb_handle) {
            self.imported.release(cb_handle, None);
        }
    }

    fn submit_scene(&self, seq: u64, layers: Vec<AslComposeLayer>) {
        self.submitted_scenes
            .lock()
            .unwrap()
            .push(layers.iter().map(|l| l.cb_handle).collect());
        if seq != 0 {
            (self.on_frame_result)(FrameResult::Presented {
                seq,
                vsync_time_ns: 1_000_000,
                present_fence: None,
                release_fences: HashMap::new(),
            });
        }
    }

    fn request_vblank(&self) {}

    fn attach_ahb_producer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> Result<u64, i32> {
        self.imported.attach_producer(ctrl_fd, side_fd)
    }

    fn import_external_ahb(
        &self,
        req: KmsImportExternalAhbReq,
        acquire_fence: Option<OwnedFd>,
    ) -> Result<u32, i32> {
        self.imported.import_external_ahb(req, acquire_fence)
    }

    fn release_external_ahb(&self, cb_handle: u32) -> Result<(), i32> {
        if self.imported.release(cb_handle, None) {
            Ok(())
        } else {
            Err(libc::ENOENT)
        }
    }

    fn attach_ahb_consumer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> Result<u64, i32> {
        self.exporter.attach_consumer(ctrl_fd, side_fd)
    }

    fn export_color_buffer_ahb(
        &self,
        cb_handle: u32,
        peer_id: u64,
        acquire_fence: Option<OwnedFd>,
    ) -> Result<ExportedColorBufferAhb, i32> {
        self.exporter
            .export_color_buffer(cb_handle, peer_id, acquire_fence)
    }
}

fn start_ahb_kms_server(
    dir: &TestDir,
    open_3d_refs: &Arc<AtomicUsize>,
) -> (PathBuf, Arc<AhbMockBackend>, KmsServer) {
    let kms_sock = dir.0.join("kms");
    let (senders, receivers) = KmsServer::prepare_channels();
    let inc = Arc::clone(open_3d_refs);
    let dec = Arc::clone(open_3d_refs);
    let imported = Arc::new(ImportedAhbStore::with_config(
        Arc::new(MockTransport {
            width: 1280,
            height: 720,
            format: 0x23,
        }),
        Duration::from_millis(500),
        |_| {},
    ));
    let exporter = Arc::new(ColorBufferAhbExporter::with_transport(
        Arc::new(MockTransport {
            width: 1080,
            height: 2400,
            format: 1,
        }),
        move |cb| {
            inc.fetch_add(1, Ordering::SeqCst);
            Some(MockHandle(cb))
        },
        move |_| {
            dec.fetch_sub(1, Ordering::SeqCst);
        },
    ));
    let backend = Arc::new(AhbMockBackend {
        imported,
        exporter,
        submitted_scenes: Mutex::new(Vec::new()),
        on_frame_result: senders.frame_result_sender(),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::new(RecordedEvents::default()) as Arc<dyn KmsEvents>,
        KmsDisplayConfig {
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale: 1.0,
            phys_width_mm: 100,
            phys_height_mm: 60,
        },
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");
    server.set_attached(true);
    (kms_sock, backend, server)
}

fn lease_frame(sender: &AhbPoolSender<MockTransport>, peer_id: u64, buf_id: u64, generation: u64) {
    sender
        .lease_to_peer(
            peer_id,
            AhbLeaseRequest {
                pool_id: 99,
                buf_id,
                generation,
                handle: MockHandle(buf_id as u32),
                meta: AhbFrameMeta {
                    crop: [0, 0, 1280, 720],
                    dataspace: 0,
                },
                acquire_fence: None,
            },
        )
        .expect("lease_to_peer");
}

fn run_producer_import_client(
    kms_sock: &std::path::Path,
    producer: &AhbPoolSender<MockTransport>,
    prod_peer_id: u64,
    ctrl_r: &OwnedFd,
    side_r: &OwnedFd,
    rel_rx: &mpsc::Receiver<(u64, u64, u64)>,
) -> u32 {
    let sock = connect_client(kms_sock).expect("connect kms");
    let (hdr, body) = send_rpc(
        &sock,
        KMS_OP_ATTACH_AHB_PRODUCER,
        1,
        &[],
        &[ctrl_r.as_fd(), side_r.as_fd()],
    );
    assert_eq!(hdr.flags, 0);
    let (att, _) = KmsAttachAhbProducerResp::read_from_prefix(&body).expect("attach resp");

    lease_frame(producer, prod_peer_id, 7, 1);
    let req1 = KmsImportExternalAhbReq {
        peer_channel_id: att.peer_channel_id,
        pool_id: 99,
        buf_id: 7,
        generation: 1,
        width: 1280,
        height: 720,
        fourcc: DRM_FORMAT_NV12,
        existing_handle: 0,
    };
    let (hdr, body) = send_rpc(&sock, KMS_OP_IMPORT_EXTERNAL_AHB, 2, req1.as_bytes(), &[]);
    assert_eq!(hdr.flags, 0);
    let (imp, _) = KmsImportExternalAhbResp::read_from_prefix(&body).expect("import resp");
    assert!(imp.cb_handle >= EXTERNAL_AHB_ID_BASE);

    scanout_external_fb(&sock, imp.cb_handle);

    // In-place mutable slot update releases generation 1 and keeps the same cb_handle.
    lease_frame(producer, prod_peer_id, 7, 2);
    let req2 = KmsImportExternalAhbReq {
        generation: 2,
        existing_handle: imp.cb_handle,
        ..req1
    };
    let (hdr, body) = send_rpc(&sock, KMS_OP_IMPORT_EXTERNAL_AHB, 5, req2.as_bytes(), &[]);
    assert_eq!(hdr.flags, 0);
    let (imp2, _) = KmsImportExternalAhbResp::read_from_prefix(&body).expect("update resp");
    assert_eq!(imp2.cb_handle, imp.cb_handle);
    assert_eq!(
        rel_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        (99, 7, 1)
    );

    release_and_verify_disconnect_cleanup(
        sock,
        producer,
        prod_peer_id,
        req1,
        imp.cb_handle,
        rel_rx,
    );
    imp.cb_handle
}

fn release_and_verify_disconnect_cleanup(
    sock: OwnedFd,
    producer: &AhbPoolSender<MockTransport>,
    prod_peer_id: u64,
    base_req: KmsImportExternalAhbReq,
    cb_handle: u32,
    rel_rx: &mpsc::Receiver<(u64, u64, u64)>,
) {
    assert_eq!(
        send_rpc(&sock, KMS_OP_RM_FB, 6, &10u32.to_le_bytes(), &[])
            .0
            .flags,
        0
    );
    let rel_req = KmsReleaseExternalAhbReq {
        cb_handle,
        reserved: 0,
    };
    assert_eq!(
        send_rpc(
            &sock,
            KMS_OP_RELEASE_EXTERNAL_AHB,
            7,
            rel_req.as_bytes(),
            &[]
        )
        .0
        .flags,
        0
    );

    // Import another handle and drop client without explicit release -> disconnect cleanup.
    lease_frame(producer, prod_peer_id, 8, 1);
    let req3 = KmsImportExternalAhbReq {
        buf_id: 8,
        generation: 1,
        existing_handle: 0,
        ..base_req
    };
    assert_eq!(
        send_rpc(&sock, KMS_OP_IMPORT_EXTERNAL_AHB, 8, req3.as_bytes(), &[])
            .0
            .flags,
        0
    );
    drop(sock);

    let mut released = vec![
        rel_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        rel_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    ];
    released.sort();
    assert_eq!(released, vec![(99, 7, 2), (99, 8, 1)]);
}

fn scanout_external_fb(sock: &OwnedFd, cb_handle: u32) {
    let add_fb = AddFbRequest {
        fb_id: 10,
        buf_kind: KMS_BUF_KIND_EXTERNAL_AHB,
        res_handle: cb_handle,
        width: 1280,
        height: 720,
        fourcc: DRM_FORMAT_NV12,
        pitch: 0,
        offset: 0,
        modifier: 0,
    };
    assert_eq!(
        send_rpc(sock, KMS_OP_ADD_FB, 3, add_fb.as_bytes(), &[])
            .0
            .flags,
        0
    );
    let commit = make_single_plane_commit(1, 10, 1280, 720);
    assert_eq!(
        send_rpc(sock, KMS_OP_ATOMIC_COMMIT, 4, &commit, &[])
            .0
            .flags,
        0
    );
    let mut ev_buf = vec![0u8; 4096];
    let (n, _) = recv_seqpacket_with_fds(sock.as_fd(), &mut ev_buf, 8).expect("flip event");
    assert_eq!(
        decode_header(&ev_buf[..n]).unwrap().0.op,
        KMS_EVENT_FLIP_COMPLETE
    );
}

#[tokio::test]
async fn kms_ahb_producer_import_update_scanout_and_disconnect_cleanup() {
    let dir = TestDir::new("producer");
    let open_3d_refs = Arc::new(AtomicUsize::new(0));
    let (kms_sock, backend, server) = start_ahb_kms_server(&dir, &open_3d_refs);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let (rel_tx, rel_rx) = mpsc::channel::<(u64, u64, u64)>();
    let producer = AhbPoolSender::new(
        Arc::new(MockTransport {
            width: 1280,
            height: 720,
            format: 0x23,
        }),
        move |p, b, g, _| {
            let _ = rel_tx.send((p, b, g));
        },
    );

    let (ctrl_s, ctrl_r) = create_seqpacket_pair().expect("ctrl pair");
    let (side_s, side_r) = create_stream_pair().expect("side pair");
    let prod_peer_id = producer.add_peer(ctrl_s, side_s).expect("add_peer");

    let cb_handle = tokio::task::spawn_blocking(move || {
        run_producer_import_client(
            &kms_sock,
            &producer,
            prod_peer_id,
            &ctrl_r,
            &side_r,
            &rel_rx,
        )
    })
    .await
    .expect("client task");

    assert_eq!(
        backend.submitted_scenes.lock().unwrap().as_slice(),
        &[vec![cb_handle]]
    );
    server.shutdown().await;
}

struct ConsumerExportArgs<'a> {
    kms_sock: &'a std::path::Path,
    consumer: &'a AhbPoolReceiver<MockTransport>,
    chan_id: u64,
    ctrl_s: OwnedFd,
    side_s: OwnedFd,
    expected_pool_id: u64,
    open_3d_refs: &'a AtomicUsize,
    frame_rx: &'a mpsc::Receiver<asl_media::ahb_pool::ReceivedAhbFrame<MockHandle>>,
}

fn run_consumer_export_client(args: ConsumerExportArgs<'_>) {
    let ConsumerExportArgs {
        kms_sock,
        consumer,
        chan_id,
        ctrl_s,
        side_s,
        expected_pool_id,
        open_3d_refs,
        frame_rx,
    } = args;
    let sock = connect_client(kms_sock).expect("connect kms");
    let (hdr, body) = send_rpc(
        &sock,
        KMS_OP_ATTACH_AHB_CONSUMER,
        1,
        &[],
        &[ctrl_s.as_fd(), side_s.as_fd()],
    );
    assert_eq!(hdr.flags, 0);
    let (att, _) = KmsAttachAhbConsumerResp::read_from_prefix(&body).expect("attach resp");

    let req = KmsExportColorBufferAhbReq {
        peer_id: att.peer_id,
        cb_handle: 0x4000_0009,
        has_acquire_fence: 0,
    };
    let (hdr, body) = send_rpc(
        &sock,
        KMS_OP_EXPORT_COLOR_BUFFER_AHB,
        2,
        req.as_bytes(),
        &[],
    );
    assert_eq!(hdr.flags, 0);
    let (exp, _) = KmsExportColorBufferAhbResp::read_from_prefix(&body).expect("export resp");
    assert_eq!(
        (exp.pool_id, exp.buf_id, exp.width, exp.height, exp.fourcc),
        (
            expected_pool_id,
            0x4000_0009,
            1080,
            2400,
            DRM_FORMAT_ABGR8888
        )
    );
    assert_eq!(open_3d_refs.load(Ordering::SeqCst), 1);

    let rx = frame_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("received exported frame");
    assert_eq!(rx.handle, MockHandle(0x4000_0009));
    assert!(rx.acquire_fence.is_none());
    consumer
        .release_lease(chan_id, rx.pool_id, rx.buf_id, rx.generation, None)
        .expect("release lease");

    let (fence_r, _fence_w) = pipe().expect("fence pipe");
    let req_f = KmsExportColorBufferAhbReq {
        has_acquire_fence: 1,
        ..req
    };
    let (hdr, _) = send_rpc(
        &sock,
        KMS_OP_EXPORT_COLOR_BUFFER_AHB,
        3,
        req_f.as_bytes(),
        &[fence_r.as_fd()],
    );
    assert_eq!(hdr.flags, 0);
    let rx_f = frame_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("received fenced frame");
    assert!(rx_f.acquire_fence.is_some());
    consumer
        .release_lease(chan_id, rx_f.pool_id, rx_f.buf_id, rx_f.generation, None)
        .expect("release fenced lease");

    // Validation: missing fence FD or non-3D cb_handle returns EINVAL.
    let (hdr, _) = send_rpc(
        &sock,
        KMS_OP_EXPORT_COLOR_BUFFER_AHB,
        4,
        req_f.as_bytes(),
        &[],
    );
    assert_eq!(hdr.flags, libc::EINVAL as u32);
    let bad_cb = KmsExportColorBufferAhbReq {
        cb_handle: 0x8000_0001,
        ..req
    };
    let (hdr, _) = send_rpc(
        &sock,
        KMS_OP_EXPORT_COLOR_BUFFER_AHB,
        5,
        bad_cb.as_bytes(),
        &[],
    );
    assert_eq!(hdr.flags, libc::EINVAL as u32);
}

#[tokio::test]
async fn kms_ahb_consumer_export_color_buffer_and_validation() {
    let dir = TestDir::new("consumer");
    let open_3d_refs = Arc::new(AtomicUsize::new(0));
    let (kms_sock, backend, server) = start_ahb_kms_server(&dir, &open_3d_refs);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let (frame_tx, frame_rx) = mpsc::channel();
    let consumer = AhbPoolReceiver::new(
        Arc::new(MockTransport {
            width: 1080,
            height: 2400,
            format: 1,
        }),
        move |f| {
            let _ = frame_tx.send(f);
        },
        |_, _, _| {},
    );
    let (ctrl_s, ctrl_r) = create_seqpacket_pair().expect("ctrl pair");
    let (side_s, side_r) = create_stream_pair().expect("side pair");
    let chan_id = consumer.add_peer(ctrl_r, side_r).expect("add_peer");
    let expected_pool_id = backend.exporter.pool_id();

    let open_refs_task = Arc::clone(&open_3d_refs);
    tokio::task::spawn_blocking(move || {
        run_consumer_export_client(ConsumerExportArgs {
            kms_sock: &kms_sock,
            consumer: &consumer,
            chan_id,
            ctrl_s,
            side_s,
            expected_pool_id,
            open_3d_refs: &open_refs_task,
            frame_rx: &frame_rx,
        });
    })
    .await
    .expect("consumer client task");

    for _ in 0..50 {
        if open_3d_refs.load(Ordering::SeqCst) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(open_3d_refs.load(Ordering::SeqCst), 0);
    server.shutdown().await;
}

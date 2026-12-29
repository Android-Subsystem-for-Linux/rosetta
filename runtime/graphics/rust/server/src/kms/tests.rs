//! End-to-end host tests covering `KmsServer` (display info, hotplug, dumb & external FB,
//! atomic commit + present fence delivery, idle `WAIT_VBLANK`), `InputHub`, and `AgentBridge`.

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zerocopy::{FromBytes, IntoBytes};

use crate::bridge::{AslComposeLayer, FrameResult, GraphicsBackend, ShmFdSource, ShmUploadError};
use crate::pixel::{DRM_FORMAT_ABGR8888, DRM_FORMAT_XRGB8888, DmabufFormatSet, PixelRect};

use asl_media::seqpacket::{
    connect_seqpacket as connect_client, recv_seqpacket_with_fds, send_seqpacket_timeout,
};

pub(super) fn send_packet_blocking(
    sock: std::os::fd::BorrowedFd<'_>,
    payload: &[u8],
    fds: &[std::os::fd::BorrowedFd<'_>],
) -> Result<(), String> {
    send_seqpacket_timeout(sock, payload, fds, Duration::from_secs(2))
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub(super) fn recv_packet_blocking(
    sock: std::os::fd::BorrowedFd<'_>,
    buf: &mut [u8],
) -> Result<(usize, Vec<OwnedFd>), String> {
    recv_seqpacket_with_fds(sock, buf, 8).map_err(|e| e.to_string())
}

use super::protocol::*;
use super::server::{KmsDisplayConfig, KmsEvents, KmsServer};

pub(super) struct TestDir(pub(super) PathBuf);

impl TestDir {
    pub(super) fn new(tag: &str) -> Self {
        static SEQ: AtomicU32 = AtomicU32::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("asl-kms-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
pub(super) struct RecordedEvents {
    pub(super) ready: AtomicBool,
    pub(super) kms_active: AtomicBool,
    pub(super) surface_presented: AtomicBool,
    pub(super) ime_active: AtomicBool,
    pub(super) ime_has_cursor: AtomicBool,
    pub(super) ime_cursor_rect: Mutex<Option<(f32, f32, f32, f32)>>,
    pub(super) ime_purpose: AtomicU32,
    pub(super) idle_inhibited: AtomicBool,
    pub(super) ime_insets_reserved: AtomicBool,
    pub(super) manual_toggle: Mutex<Option<bool>>,
    pub(super) clipboard: Mutex<Option<(String, Vec<u8>)>>,
}

impl KmsEvents for RecordedEvents {
    fn on_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::Release);
    }

    fn on_kms_active(&self, active: bool) {
        self.kms_active.store(active, Ordering::Release);
    }

    fn on_surface_presented(&self, presented: bool) {
        self.surface_presented.store(presented, Ordering::Release);
    }

    fn on_clipboard(&self, mime_type: String, data: Vec<u8>) {
        *self.clipboard.lock().unwrap() = Some((mime_type, data));
    }

    fn on_ime_state(
        &self,
        active: bool,
        has_cursor_rect: bool,
        cursor_x: f32,
        cursor_y: f32,
        width: f32,
        height: f32,
        content_purpose: i32,
    ) {
        self.ime_active.store(active, Ordering::Release);
        self.ime_has_cursor
            .store(has_cursor_rect, Ordering::Release);
        *self.ime_cursor_rect.lock().unwrap() =
            has_cursor_rect.then_some((cursor_x, cursor_y, width, height));
        self.ime_purpose
            .store(content_purpose as u32, Ordering::Release);
    }

    fn on_idle_inhibit(&self, inhibited: bool) {
        self.idle_inhibited.store(inhibited, Ordering::Release);
    }

    fn on_manual_ime_toggle(&self, show: bool) {
        *self.manual_toggle.lock().unwrap() = Some(show);
    }

    fn on_ime_insets_reserved(&self, reserved: bool) {
        self.ime_insets_reserved.store(reserved, Ordering::Release);
    }
}

pub(super) struct MockBackend {
    pub(super) next_2d: AtomicU32,
    pub(super) open_cbs: Mutex<HashMap<u32, usize>>,
    pub(super) uploaded_2d: Mutex<Vec<u32>>,
    pub(super) submitted_scenes: Mutex<Vec<(u64, Vec<u32>)>>,
    pub(super) submitted_kms_sizes: Mutex<Vec<(u64, u32, u32)>>,
    pub(super) on_frame_result: Arc<dyn Fn(FrameResult) + Send + Sync>,
    pub(super) on_vblank: Arc<dyn Fn(u64) + Send + Sync>,
}

impl GraphicsBackend for MockBackend {
    fn create_2d_buffer(&self, _width: i32, _height: i32, _drm_fourcc: u32) -> Option<u32> {
        let id = self.next_2d.fetch_add(1, Ordering::Relaxed);
        self.open_cbs.lock().unwrap().insert(id, 1);
        Some(id)
    }

    fn upload_2d_buffer(
        &self,
        cb_handle: u32,
        _rect: PixelRect,
        _source: ShmFdSource<'_>,
    ) -> Result<(), ShmUploadError> {
        self.uploaded_2d.lock().unwrap().push(cb_handle);
        Ok(())
    }

    fn open_color_buffer(&self, cb_handle: u32) -> bool {
        let mut map = self.open_cbs.lock().unwrap();
        *map.entry(cb_handle).or_insert(0) += 1;
        true
    }

    fn close_color_buffer(&self, cb_handle: u32) {
        let mut map = self.open_cbs.lock().unwrap();
        if let Some(rc) = map.get_mut(&cb_handle) {
            *rc = rc.saturating_sub(1);
            if *rc == 0 {
                map.remove(&cb_handle);
            }
        }
    }

    fn submit_scene(
        &self,
        seq: u64,
        kms_width: u32,
        kms_height: u32,
        layers: Vec<AslComposeLayer>,
    ) {
        let cbs: Vec<u32> = layers.iter().map(|l| l.cb_handle).collect();
        self.submitted_scenes.lock().unwrap().push((seq, cbs));
        self.submitted_kms_sizes
            .lock()
            .unwrap()
            .push((seq, kms_width, kms_height));
        if seq != 0 {
            (self.on_frame_result)(FrameResult::Presented {
                seq,
                vsync_time_ns: 123_456_789,
                present_fence: None,
            });
        }
    }

    fn request_vblank(&self) {
        (self.on_vblank)(987_654_321);
    }
}

pub(super) fn make_add_fb(
    fb_id: u32,
    buf_kind: u32,
    res_handle: u32,
    width: u32,
    height: u32,
    fourcc: u32,
    pitch: u32,
) -> AddFbRequest {
    AddFbRequest {
        fb_id,
        buf_kind,
        res_handle,
        width,
        height,
        fourcc,
        pitch,
        offset: 0,
        modifier: 0,
    }
}

pub(super) fn make_single_plane_commit(commit_id: u64, fb_id: u32, w: u32, h: u32) -> Vec<u8> {
    let hdr = KmsCommitHeader {
        commit_id,
        active: 1,
        flags: KMS_COMMIT_FLAG_WANT_FLIP_EVENT,
        num_planes: 1,
        total_rects: 0,
    };
    let plane = KmsPlane {
        plane_idx: 0,
        fb_id,
        src_x: 0,
        src_y: 0,
        src_w: w << 16,
        src_h: h << 16,
        crtc_x: 0,
        crtc_y: 0,
        crtc_w: w,
        crtc_h: h,
        hotspot_x: 0,
        hotspot_y: 0,
        alpha: 0xffff,
        blend_mode: KMS_BLEND_NONE,
        fence_idx: -1,
        damage_count: 0,
    };
    let mut out = Vec::with_capacity(KMS_WIRE_COMMIT_HDR + KMS_WIRE_PLANE_SIZE);
    out.extend_from_slice(hdr.as_bytes());
    out.extend_from_slice(plane.as_bytes());
    out
}

pub(super) fn send_rpc_and_recv(
    sock: &OwnedFd,
    op: u32,
    req_id: u32,
    payload: &[u8],
    fds: &[std::os::fd::BorrowedFd<'_>],
) -> (KmsHeader, Vec<u8>) {
    let pkt = encode_packet(op, req_id, 0, payload);
    send_packet_blocking(sock.as_fd(), &pkt, fds).expect("send rpc");
    let mut buf = vec![0u8; 4096];
    let (n, _) = recv_packet_blocking(sock.as_fd(), &mut buf).expect("recv resp");
    let (hdr, body) = decode_header(&buf[..n]).expect("valid resp header");
    (hdr, body.to_vec())
}

#[tokio::test]
async fn kms_server_atomic_commit_hotplug_and_vblank_roundtrip() {
    let dir = TestDir::new("kms");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let backend = Arc::new(MockBackend {
        next_2d: AtomicU32::new(0x8000_0001),
        open_cbs: Mutex::new(HashMap::new()),
        uploaded_2d: Mutex::new(Vec::new()),
        submitted_scenes: Mutex::new(Vec::new()),
        submitted_kms_sizes: Mutex::new(Vec::new()),
        on_frame_result: senders.frame_result_sender(),
        on_vblank: senders.vblank_notifier(),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn GraphicsBackend>,
        Arc::clone(&events) as Arc<dyn KmsEvents>,
        KmsDisplayConfig {
            width: 1080,
            height: 2400,
            refresh_mhz: 120_000,
            scale: 2.0,
            phys_width_mm: 70,
            phys_height_mm: 155,
        },
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");

    server.set_attached(true);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(events.ready.load(Ordering::Acquire));

    let sock_path = kms_sock.clone();
    let client_task = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect kms");

        // 1. GET_DISPLAY_INFO
        let (hdr, body) = send_rpc_and_recv(&sock, KMS_OP_GET_DISPLAY_INFO, 1, &[], &[]);
        assert_eq!(hdr.flags, 0);
        let (info, _) = KmsDisplayInfoHeader::read_from_prefix(&body).expect("display info");
        assert_eq!(
            (info.width, info.height, info.refresh_mhz, info.flags),
            (1080, 2400, 120_000, 1)
        );

        // 2. ADD_FB (external virtgpu resource)
        let add_body = make_add_fb(
            10,
            KMS_BUF_KIND_VIRTGPU_RES,
            0x4000_0007,
            1080,
            2400,
            DRM_FORMAT_ABGR8888,
            0,
        );
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 2, add_body.as_bytes(), &[]);
        assert_eq!(hdr.flags, 0);

        // 3. ADD_FB (dumb memfd cursor)
        let cursor_path = dir.0.join("cursor.bin");
        let mut cursor_file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&cursor_path)
            .expect("create cursor file");
        cursor_file.write_all(&vec![0xffu8; 64 * 64 * 4]).unwrap();
        let add_dumb = make_add_fb(
            11,
            KMS_BUF_KIND_DUMB,
            0,
            64,
            64,
            DRM_FORMAT_XRGB8888,
            64 * 4,
        );
        let (hdr, _) = send_rpc_and_recv(
            &sock,
            KMS_OP_ADD_FB,
            3,
            add_dumb.as_bytes(),
            &[cursor_file.as_fd()],
        );
        assert_eq!(hdr.flags, 0);

        // 4. ATOMIC_COMMIT with primary + cursor
        let commit_hdr = KmsCommitHeader {
            commit_id: 42,
            active: 1,
            flags: KMS_COMMIT_FLAG_WANT_FLIP_EVENT,
            num_planes: 2,
            total_rects: 0,
        };
        let primary = KmsPlane {
            plane_idx: 0,
            fb_id: 10,
            src_x: 0,
            src_y: 0,
            src_w: 1080 << 16,
            src_h: 2400 << 16,
            crtc_x: 0,
            crtc_y: 0,
            crtc_w: 1080,
            crtc_h: 2400,
            hotspot_x: 0,
            hotspot_y: 0,
            alpha: 0xffff,
            blend_mode: KMS_BLEND_NONE,
            fence_idx: -1,
            damage_count: 0,
        };
        let cursor = KmsPlane {
            plane_idx: 3,
            fb_id: 11,
            src_x: 0,
            src_y: 0,
            src_w: 64 << 16,
            src_h: 64 << 16,
            crtc_x: 100,
            crtc_y: 200,
            crtc_w: 64,
            crtc_h: 64,
            hotspot_x: 0,
            hotspot_y: 0,
            alpha: 0xffff,
            blend_mode: KMS_BLEND_PREMULTIPLIED,
            fence_idx: -1,
            damage_count: 0,
        };
        let mut commit = Vec::with_capacity(KMS_WIRE_COMMIT_HDR + 2 * KMS_WIRE_PLANE_SIZE);
        commit.extend_from_slice(commit_hdr.as_bytes());
        commit.extend_from_slice(primary.as_bytes());
        commit.extend_from_slice(cursor.as_bytes());

        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 4, &commit, &[]);
        assert_eq!(hdr.flags, 0);

        // Expect async FLIP_COMPLETE event with commit_id=42 and vsync_time_ns=123_456_789.
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("recv flip event");
        let (ev_hdr, ev_body) = decode_header(&ev_buf[..n]).expect("valid flip event");
        assert_eq!(ev_hdr.op, KMS_EVENT_FLIP_COMPLETE);
        assert_eq!(ev_hdr.req_id, 0);
        let (flip, _) = KmsFlipCompleteEvent::read_from_prefix(ev_body).expect("flip event");
        assert_eq!(flip.commit_id, 42);
        assert_eq!(flip.ts_ns, 123_456_789);

        // 5. WAIT_VBLANK
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_WAIT_VBLANK, 5, &1u64.to_le_bytes(), &[]);
        assert_eq!(hdr.flags, 0);
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("recv vblank");
        let (vb_hdr, vb_body) = decode_header(&ev_buf[..n]).expect("valid vblank");
        assert_eq!(vb_hdr.op, KMS_EVENT_VBLANK);
        let (vblank, _) = KmsVBlankEvent::read_from_prefix(vb_body).expect("vblank event");
        assert_eq!(vblank.ts_ns, 987_654_321);

        // 6. RM_FB both buffers
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_RM_FB, 6, &10u32.to_le_bytes(), &[]);
        assert_eq!(hdr.flags, 0);
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_RM_FB, 7, &11u32.to_le_bytes(), &[]);
        assert_eq!(hdr.flags, 0);
        sock
    });

    let sock = client_task.await.expect("client task");
    assert!(events.kms_active.load(Ordering::Acquire));
    assert!(events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.uploaded_2d.lock().unwrap().len(), 1);
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 1);

    // Trigger scale hotplug event and verify client receives DISPLAY_CHANGED.
    server.update_scale(1.5);
    let hotplug_task = tokio::task::spawn_blocking(move || {
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("recv hotplug");
        let (hdr, body) = decode_header(&ev_buf[..n]).expect("valid hotplug");
        assert_eq!(hdr.op, KMS_EVENT_DISPLAY_CHANGED);
        let (info, _) = KmsDisplayInfoHeader::read_from_prefix(body).expect("hotplug info");
        assert_eq!((info.width, info.height), (1080, 2400));
        // 1080px at 1.5x (144 DPI) -> ~191 mm (vs 143 mm at 2.0x).
        assert!(info.mm_width > 180);
        drop(sock);
    });
    hotplug_task.await.expect("hotplug task");

    // Wait for disconnect cleanup to drop all open color buffers cleanly.
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(backend.open_cbs.lock().unwrap().is_empty());
    assert!(!events.kms_active.load(Ordering::Acquire));
    assert!(!events.surface_presented.load(Ordering::Acquire));
    server.shutdown().await;
}

#[tokio::test]
async fn slow_import_external_ahb_does_not_block_kms_event_loop() {
    use std::sync::mpsc;

    struct BlockingImportBackend {
        inner: MockBackend,
        entered_tx: Mutex<Option<mpsc::Sender<()>>>,
        release_rx: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl GraphicsBackend for BlockingImportBackend {
        fn create_2d_buffer(&self, w: i32, h: i32, f: u32) -> Option<u32> {
            self.inner.create_2d_buffer(w, h, f)
        }
        fn upload_2d_buffer(
            &self,
            cb: u32,
            r: PixelRect,
            s: ShmFdSource<'_>,
        ) -> Result<(), ShmUploadError> {
            self.inner.upload_2d_buffer(cb, r, s)
        }
        fn open_color_buffer(&self, cb: u32) -> bool {
            self.inner.open_color_buffer(cb)
        }
        fn close_color_buffer(&self, cb: u32) {
            self.inner.close_color_buffer(cb)
        }
        fn submit_scene(
            &self,
            seq: u64,
            kms_width: u32,
            kms_height: u32,
            layers: Vec<AslComposeLayer>,
        ) {
            self.inner.submit_scene(seq, kms_width, kms_height, layers)
        }
        fn request_vblank(&self) {
            self.inner.request_vblank()
        }
        fn import_external_ahb(
            &self,
            _req: asl_abi_kms::KmsImportExternalAhbReq,
            _acquire_fence: Option<OwnedFd>,
        ) -> Result<u32, i32> {
            if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.release_rx.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(2));
            }
            Ok(0xC000_0001)
        }
        fn release_external_ahb(&self, _cb_handle: u32) -> Result<(), i32> {
            Ok(())
        }
    }

    let tmp = TestDir::new("async-ahb");
    let sock_path = tmp.0.join("kms");
    let (senders, receivers) = KmsServer::prepare_channels();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let backend = Arc::new(BlockingImportBackend {
        inner: MockBackend {
            next_2d: AtomicU32::new(0x8000_0001),
            open_cbs: Mutex::new(HashMap::new()),
            uploaded_2d: Mutex::new(Vec::new()),
            submitted_scenes: Mutex::new(Vec::new()),
            submitted_kms_sizes: Mutex::new(Vec::new()),
            on_frame_result: senders.frame_result_sender(),
            on_vblank: senders.vblank_notifier(),
        },
        entered_tx: Mutex::new(Some(entered_tx)),
        release_rx: Mutex::new(Some(release_rx)),
    });
    let events = Arc::new(RecordedEvents::default());
    let server = KmsServer::start(
        sock_path.clone(),
        backend,
        events,
        KmsDisplayConfig::default(),
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");

    let client_task = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect");
        let import_req = asl_abi_kms::KmsImportExternalAhbReq {
            peer_channel_id: 1,
            pool_id: 2,
            buf_id: 3,
            generation: 4,
            existing_handle: 0,
            width: 1280,
            height: 720,
            fourcc: DRM_FORMAT_ABGR8888,
        };
        let pkt_import = encode_packet(KMS_OP_IMPORT_EXTERNAL_AHB, 100, 0, import_req.as_bytes());
        send_packet_blocking(sock.as_fd(), &pkt_import, &[]).expect("send import");
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("import_external_ahb entered");

        // While import_external_ahb is blocked, GET_DISPLAY_INFO must still complete immediately.
        let (hdr, _body) = send_rpc_and_recv(&sock, KMS_OP_GET_DISPLAY_INFO, 101, &[], &[]);
        assert_eq!(hdr.op, KMS_OP_GET_DISPLAY_INFO);
        assert_eq!(hdr.req_id, 101);
        assert_eq!(hdr.flags, 0);

        // Now unblock the slow import and verify its reply arrives with cb_handle=0xC000_0001.
        release_tx.send(()).expect("unblock import");
        let mut buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut buf).expect("recv import resp");
        let (ihdr, ibody) = decode_header(&buf[..n]).expect("valid import header");
        assert_eq!(ihdr.op, KMS_OP_IMPORT_EXTERNAL_AHB);
        assert_eq!(ihdr.req_id, 100);
        assert_eq!(ihdr.flags, 0);
        assert_eq!(
            u32::from_le_bytes(ibody[..4].try_into().unwrap()),
            0xC000_0001
        );
    });

    client_task.await.expect("client task");
    server.shutdown().await;
}

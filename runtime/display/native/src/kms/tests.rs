//! End-to-end host tests covering `KmsServer` (display info, hotplug, dumb & external FB,
//! atomic commit + present fence delivery, idle `WAIT_VBLANK`), `InputHub`, and `AgentBridge`.

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use prost::Message;
use tokio::net::UnixStream;

use crate::bridge::{AslComposeLayer, DisplayBackend, FrameResult, ShmFdSource, ShmUploadError};
use crate::pixel::{DRM_FORMAT_ABGR8888, DRM_FORMAT_XRGB8888, DmabufFormatSet, PixelRect};

use crate::seqpacket::{connect_client, recv_packet_blocking, send_packet_blocking};

use super::agent::{AgentBridge, encode_frame, pb};
use super::input::{INPUT_DEV_GEOMETRY, INPUT_DEV_IME_COMMIT, INPUT_DEV_KEYBOARD, InputHub};
use super::protocol::*;
use super::server::{KmsDisplayConfig, KmsEvents, KmsServer};

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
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
struct RecordedEvents {
    ready: AtomicBool,
    kms_active: AtomicBool,
    surface_presented: AtomicBool,
    ime_active: AtomicBool,
    ime_has_cursor: AtomicBool,
    ime_cursor_rect: Mutex<Option<(f32, f32, f32, f32)>>,
    ime_purpose: AtomicU32,
    idle_inhibited: AtomicBool,
    ime_insets_reserved: AtomicBool,
    manual_toggle: Mutex<Option<bool>>,
    clipboard: Mutex<Option<(String, Vec<u8>)>>,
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
        _content_hint: i32,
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

struct MockBackend {
    next_2d: AtomicU32,
    open_cbs: Mutex<HashMap<u32, usize>>,
    uploaded_2d: Mutex<Vec<u32>>,
    submitted_scenes: Mutex<Vec<(u64, Vec<u32>)>>,
    on_frame_result: Arc<dyn Fn(FrameResult) + Send + Sync>,
    on_vblank: Arc<dyn Fn(u64) + Send + Sync>,
}

impl DisplayBackend for MockBackend {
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

    fn submit_scene(&self, seq: u64, layers: Vec<AslComposeLayer>) {
        let cbs: Vec<u32> = layers.iter().map(|l| l.cb_handle).collect();
        self.submitted_scenes.lock().unwrap().push((seq, cbs));
        if seq != 0 {
            (self.on_frame_result)(FrameResult::Presented {
                seq,
                vsync_time_ns: 123_456_789,
                present_fence: None,
                release_fences: HashMap::new(),
            });
        }
    }

    fn request_vblank(&self) {
        (self.on_vblank)(987_654_321);
    }
}

fn send_rpc_and_recv(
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
        on_frame_result: senders.frame_result_sender(),
        on_vblank: senders.vblank_notifier(),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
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
        assert_eq!(read_u32(&body, 0), Some(1080));
        assert_eq!(read_u32(&body, 4), Some(2400));
        assert_eq!(read_u32(&body, 8), Some(120_000));
        assert_eq!(read_u32(&body, 24), Some(1));

        // 2. ADD_FB (external virtgpu resource)
        let mut add_body = [0u8; 40];
        add_body[0..4].copy_from_slice(&10u32.to_le_bytes()); // fb_id=10
        add_body[4..8].copy_from_slice(&KMS_BUF_KIND_VIRTGPU_RES.to_le_bytes());
        add_body[8..12].copy_from_slice(&0x4000_0007u32.to_le_bytes()); // res_handle
        add_body[12..16].copy_from_slice(&1080u32.to_le_bytes());
        add_body[16..20].copy_from_slice(&2400u32.to_le_bytes());
        add_body[20..24].copy_from_slice(&DRM_FORMAT_ABGR8888.to_le_bytes());
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 2, &add_body, &[]);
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
        let mut add_dumb = [0u8; 40];
        add_dumb[0..4].copy_from_slice(&11u32.to_le_bytes());
        add_dumb[4..8].copy_from_slice(&KMS_BUF_KIND_DUMB.to_le_bytes());
        add_dumb[12..16].copy_from_slice(&64u32.to_le_bytes());
        add_dumb[16..20].copy_from_slice(&64u32.to_le_bytes());
        add_dumb[20..24].copy_from_slice(&DRM_FORMAT_XRGB8888.to_le_bytes());
        add_dumb[24..28].copy_from_slice(&(64u32 * 4).to_le_bytes());
        let (hdr, _) =
            send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 3, &add_dumb, &[cursor_file.as_fd()]);
        assert_eq!(hdr.flags, 0);

        // 4. ATOMIC_COMMIT with primary + cursor
        let mut commit = vec![0u8; KMS_WIRE_COMMIT_HDR + 2 * KMS_WIRE_PLANE_SIZE];
        commit[0..8].copy_from_slice(&42u64.to_le_bytes()); // commit_id=42
        commit[8..12].copy_from_slice(&1u32.to_le_bytes()); // active=1
        commit[12..16].copy_from_slice(&KMS_COMMIT_FLAG_WANT_FLIP_EVENT.to_le_bytes());
        commit[16..20].copy_from_slice(&2u32.to_le_bytes()); // num_planes=2
        // Plane 0 (primary)
        let p0 = KMS_WIRE_COMMIT_HDR;
        commit[p0..p0 + 4].copy_from_slice(&0u32.to_le_bytes());
        commit[p0 + 4..p0 + 8].copy_from_slice(&10u32.to_le_bytes());
        commit[p0 + 16..p0 + 20].copy_from_slice(&(1080u32 << 16).to_le_bytes());
        commit[p0 + 20..p0 + 24].copy_from_slice(&(2400u32 << 16).to_le_bytes());
        commit[p0 + 32..p0 + 36].copy_from_slice(&1080u32.to_le_bytes());
        commit[p0 + 36..p0 + 40].copy_from_slice(&2400u32.to_le_bytes());
        commit[p0 + 48..p0 + 52].copy_from_slice(&0xffffu32.to_le_bytes());
        commit[p0 + 56..p0 + 60].copy_from_slice(&(-1i32).to_le_bytes());
        // Plane 3 (cursor)
        let p1 = p0 + KMS_WIRE_PLANE_SIZE;
        commit[p1..p1 + 4].copy_from_slice(&3u32.to_le_bytes());
        commit[p1 + 4..p1 + 8].copy_from_slice(&11u32.to_le_bytes());
        commit[p1 + 16..p1 + 20].copy_from_slice(&(64u32 << 16).to_le_bytes());
        commit[p1 + 20..p1 + 24].copy_from_slice(&(64u32 << 16).to_le_bytes());
        commit[p1 + 24..p1 + 28].copy_from_slice(&100i32.to_le_bytes());
        commit[p1 + 28..p1 + 32].copy_from_slice(&200i32.to_le_bytes());
        commit[p1 + 32..p1 + 36].copy_from_slice(&64u32.to_le_bytes());
        commit[p1 + 36..p1 + 40].copy_from_slice(&64u32.to_le_bytes());
        commit[p1 + 48..p1 + 52].copy_from_slice(&0xffffu32.to_le_bytes());
        commit[p1 + 52..p1 + 56].copy_from_slice(&KMS_BLEND_PREMULTIPLIED.to_le_bytes());
        commit[p1 + 56..p1 + 60].copy_from_slice(&(-1i32).to_le_bytes());

        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 4, &commit, &[]);
        assert_eq!(hdr.flags, 0);

        // Expect async FLIP_COMPLETE event with commit_id=42 and vsync_time_ns=123_456_789.
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("recv flip event");
        let (ev_hdr, ev_body) = decode_header(&ev_buf[..n]).expect("valid flip event");
        assert_eq!(ev_hdr.op, KMS_EVENT_FLIP_COMPLETE);
        assert_eq!(ev_hdr.req_id, 0);
        assert_eq!(read_u64(ev_body, 0), Some(42));
        assert_eq!(read_u64(ev_body, 16), Some(123_456_789));

        // 5. WAIT_VBLANK
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_WAIT_VBLANK, 5, &1u64.to_le_bytes(), &[]);
        assert_eq!(hdr.flags, 0);
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("recv vblank");
        let (vb_hdr, vb_body) = decode_header(&ev_buf[..n]).expect("valid vblank");
        assert_eq!(vb_hdr.op, KMS_EVENT_VBLANK);
        assert_eq!(read_u64(vb_body, 8), Some(987_654_321));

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
        assert_eq!(read_u32(body, 0), Some(1080));
        assert_eq!(read_u32(body, 4), Some(2400));
        // 1080px at 1.5x (144 DPI) -> ~191 mm (vs 143 mm at 2.0x).
        assert!(read_u32(body, 12).unwrap() > 180);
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
async fn kms_server_pipelined_commit_pins_displaced_buffer_until_presented() {
    let dir = TestDir::new("kms-commit");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let frame_tx = senders.frame_result_sender();

    struct DeferredBackend {
        open_cbs: Mutex<HashMap<u32, usize>>,
        seqs: Mutex<Vec<u64>>,
    }
    impl DisplayBackend for DeferredBackend {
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
            *self.open_cbs.lock().unwrap().entry(cb_handle).or_insert(0) += 1;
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
        fn submit_scene(&self, seq: u64, _: Vec<AslComposeLayer>) {
            self.seqs.lock().unwrap().push(seq);
        }
        fn request_vblank(&self) {}
    }

    let backend = Arc::new(DeferredBackend {
        open_cbs: Mutex::new(HashMap::new()),
        seqs: Mutex::new(Vec::new()),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::clone(&events) as Arc<dyn KmsEvents>,
        KmsDisplayConfig::default(),
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");
    server.set_attached(true);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let sock = tokio::task::spawn_blocking(move || connect_client(&kms_sock).expect("connect"))
        .await
        .unwrap();

    let add_ext = |sock: &OwnedFd, req_id: u32, fb_id: u32, handle: u32| {
        let mut body = [0u8; 40];
        body[0..4].copy_from_slice(&fb_id.to_le_bytes());
        body[4..8].copy_from_slice(&KMS_BUF_KIND_VIRTGPU_RES.to_le_bytes());
        body[8..12].copy_from_slice(&handle.to_le_bytes());
        body[12..16].copy_from_slice(&1080u32.to_le_bytes());
        body[16..20].copy_from_slice(&1920u32.to_le_bytes());
        body[20..24].copy_from_slice(&DRM_FORMAT_ABGR8888.to_le_bytes());
        let (hdr, _) = send_rpc_and_recv(sock, KMS_OP_ADD_FB, req_id, &body, &[]);
        assert_eq!(hdr.flags, 0);
    };
    let make_commit = |commit_id: u64, fb_id: u32| {
        let mut c = vec![0u8; KMS_WIRE_COMMIT_HDR + KMS_WIRE_PLANE_SIZE];
        c[0..8].copy_from_slice(&commit_id.to_le_bytes());
        c[8..12].copy_from_slice(&1u32.to_le_bytes());
        c[12..16].copy_from_slice(&KMS_COMMIT_FLAG_WANT_FLIP_EVENT.to_le_bytes());
        c[16..20].copy_from_slice(&1u32.to_le_bytes());
        let p = KMS_WIRE_COMMIT_HDR;
        c[p + 4..p + 8].copy_from_slice(&fb_id.to_le_bytes());
        c[p + 16..p + 20].copy_from_slice(&(1080u32 << 16).to_le_bytes());
        c[p + 20..p + 24].copy_from_slice(&(1920u32 << 16).to_le_bytes());
        c[p + 32..p + 36].copy_from_slice(&1080u32.to_le_bytes());
        c[p + 36..p + 40].copy_from_slice(&1920u32.to_le_bytes());
        c[p + 48..p + 52].copy_from_slice(&0xffffu32.to_le_bytes());
        c[p + 56..p + 60].copy_from_slice(&(-1i32).to_le_bytes());
        c
    };

    let sock = tokio::task::spawn_blocking(move || {
        add_ext(&sock, 1, 10, 0x1001);
        add_ext(&sock, 2, 11, 0x1002);
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 3, &make_commit(1, 10), &[]);
        assert_eq!(hdr.flags, 0);
        sock
    })
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(20)).await;
    let seq1 = backend.seqs.lock().unwrap()[0];
    frame_tx(FrameResult::Committed {
        seq: seq1,
        vsync_time_ns: 1000,
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(events.surface_presented.load(Ordering::Acquire));

    // Commit frame 2 (fb 11) and immediately remove fb 10 before frame 2's Presented arrives.
    let sock = tokio::task::spawn_blocking(move || {
        let mut ev = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev).expect("flip 1");
        let (h, b) = decode_header(&ev[..n]).unwrap();
        assert_eq!(h.op, KMS_EVENT_FLIP_COMPLETE);
        assert_eq!(read_u64(b, 0), Some(1));

        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 4, &make_commit(2, 11), &[]);
        assert_eq!(hdr.flags, 0);
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_RM_FB, 5, &10u32.to_le_bytes(), &[]);
        assert_eq!(hdr.flags, 0);
        sock
    })
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(20)).await;
    let seq2 = backend.seqs.lock().unwrap()[1];
    frame_tx(FrameResult::Committed {
        seq: seq2,
        vsync_time_ns: 2000,
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Frame 2 committed: flip 2 event is delivered, while displaced buffer 0x1001 stays pinned.
    let sock = tokio::task::spawn_blocking(move || {
        let mut ev = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev).expect("flip 2");
        let (h, b) = decode_header(&ev[..n]).unwrap();
        assert_eq!(h.op, KMS_EVENT_FLIP_COMPLETE);
        assert_eq!(read_u64(b, 0), Some(2));
        sock
    })
    .await
    .unwrap();
    assert!(backend.open_cbs.lock().unwrap().contains_key(&0x1001));

    // Once OnComplete (Presented) arrives for seq2, displaced buffer 0x1001 is released.
    frame_tx(FrameResult::Presented {
        seq: seq2,
        vsync_time_ns: 2500,
        present_fence: None,
        release_fences: HashMap::new(),
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!backend.open_cbs.lock().unwrap().contains_key(&0x1001));
    assert!(backend.open_cbs.lock().unwrap().contains_key(&0x1002));
    drop(sock);
    server.shutdown().await;
}

#[tokio::test]
async fn input_hub_delivers_geometry_evdev_and_ime_over_channel() {
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RecordedIme {
        preedit: String,
        commit: String,
        clear_preedit: bool,
        del_before: i32,
        del_after: i32,
    }
    let dir = TestDir::new("input");
    let sock_path = dir.0.join("input");
    let ime_log: Arc<Mutex<Vec<RecordedIme>>> = Arc::new(Mutex::new(Vec::new()));
    let ime_log_cb = Arc::clone(&ime_log);
    let activity_count = Arc::new(AtomicUsize::new(0));
    let activity_cb = Arc::clone(&activity_count);
    let hub = InputHub::start(
        sock_path.clone(),
        Arc::new(
            move |preedit, commit, clear_preedit, del_before, del_after| {
                ime_log_cb.lock().unwrap().push(RecordedIme {
                    preedit,
                    commit,
                    clear_preedit,
                    del_before,
                    del_after,
                });
            },
        ),
        Some(Arc::new(move || {
            activity_cb.fetch_add(1, Ordering::Relaxed);
        })),
        &tokio::runtime::Handle::current(),
    )
    .expect("start InputHub");
    hub.update_geometry_mm(69, 154);

    let reader = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect input");
        let mut buf = vec![0u8; 1024];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut buf).expect("recv geometry");
        assert_eq!(n, 12);
        assert_eq!(buf[0], INPUT_DEV_GEOMETRY);
        assert_eq!(read_u32(&buf, 4), Some(69));
        assert_eq!(read_u32(&buf, 8), Some(154));

        let (n2, _) = recv_packet_blocking(sock.as_fd(), &mut buf).expect("recv key pkt");
        assert_eq!(n2, 28);
        assert_eq!(buf[0], INPUT_DEV_KEYBOARD);
        assert_eq!(buf[1], 1);
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    let client_fd = hub.open_channel().expect("open_channel");
    let mut key_pkt = vec![0u8; 28];
    key_pkt[0] = INPUT_DEV_KEYBOARD;
    key_pkt[1] = 1;
    send_packet_blocking(client_fd.as_fd(), &key_pkt, &[]).expect("send key pkt");

    // Send IME commit packet over the same direct SOCK_SEQPACKET channel.
    let preedit = "ni";
    let commit = "你";
    let mut ime_pkt = Vec::new();
    ime_pkt.extend_from_slice(&[INPUT_DEV_IME_COMMIT, 1, 0, 0]);
    ime_pkt.extend_from_slice(&1i32.to_le_bytes());
    ime_pkt.extend_from_slice(&0i32.to_le_bytes());
    ime_pkt.extend_from_slice(&(preedit.len() as u32).to_le_bytes());
    ime_pkt.extend_from_slice(&(commit.len() as u32).to_le_bytes());
    ime_pkt.extend_from_slice(preedit.as_bytes());
    ime_pkt.extend_from_slice(commit.as_bytes());
    send_packet_blocking(client_fd.as_fd(), &ime_pkt, &[]).expect("send ime pkt");

    reader.await.expect("input reader");
    tokio::time::sleep(Duration::from_millis(30)).await;
    let got = ime_log.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![RecordedIme {
            preedit: "ni".to_owned(),
            commit: "你".to_owned(),
            clear_preedit: true,
            del_before: 1,
            del_after: 0,
        }]
    );
    // Geometry updates do not fire input activity; the keyboard and IME packets do (2 events).
    assert_eq!(activity_count.load(Ordering::Relaxed), 2);
    hub.shutdown().await;
}

#[tokio::test]
async fn agent_bridge_exchanges_ime_clipboard_and_inhibit_messages() {
    let dir = TestDir::new("agent");
    let sock_path = dir.0.join("s").join("agent");
    let events = Arc::new(RecordedEvents::default());
    let output_mgr_active = Arc::new(AtomicBool::new(false));
    let om_flag = Arc::clone(&output_mgr_active);
    let bridge = AgentBridge::start(
        sock_path.clone(),
        Arc::clone(&events) as Arc<dyn KmsEvents>,
        Arc::new(move |active| om_flag.store(active, Ordering::Release)),
        &tokio::runtime::Handle::current(),
    )
    .expect("start AgentBridge");
    bridge.set_display_config(1080, 2400, 120_000, 2.0);

    let stream = UnixStream::connect(&sock_path)
        .await
        .expect("connect agent");
    // Newly connected client receives the cached DisplayConfig immediately.
    let mut cfg_len_buf = [0u8; 4];
    let mut cfg_off = 0;
    while cfg_off < 4 {
        stream.readable().await.unwrap();
        if let Ok(n) = stream.try_read(&mut cfg_len_buf[cfg_off..]) {
            cfg_off += n;
        }
    }
    let cfg_body_len = u32::from_le_bytes(cfg_len_buf) as usize;
    let mut cfg_body = vec![0u8; cfg_body_len];
    let mut cfg_boff = 0;
    while cfg_boff < cfg_body_len {
        stream.readable().await.unwrap();
        if let Ok(n) = stream.try_read(&mut cfg_body[cfg_boff..]) {
            cfg_boff += n;
        }
    }
    let cfg_decoded = pb::HostToGuest::decode(&cfg_body[..]).expect("decode initial DisplayConfig");
    match cfg_decoded.payload {
        Some(pb::host_to_guest::Payload::DisplayConfig(c)) => {
            assert_eq!((c.width, c.height, c.refresh_mhz), (1080, 2400, 120_000));
        }
        other => panic!("expected DisplayConfig, got {other:?}"),
    }

    let guest_msgs = [
        pb::GuestToHost {
            payload: Some(pb::guest_to_host::Payload::ImeState(pb::ImeState {
                active: true,
                cursor_x: 0.2,
                cursor_y: 0.85,
                cursor_w: 0.01,
                cursor_h: 0.03,
                content_purpose: 7,
                content_hint: 0,
                has_cursor_rect: true,
            })),
        },
        pb::GuestToHost {
            payload: Some(pb::guest_to_host::Payload::ClipboardChanged(
                pb::ClipboardPayload {
                    mime_type: "text/plain;charset=utf-8".into(),
                    data: b"hello".to_vec(),
                },
            )),
        },
        pb::GuestToHost {
            payload: Some(pb::guest_to_host::Payload::IdleInhibit(pb::IdleInhibit {
                inhibited: true,
            })),
        },
        pb::GuestToHost {
            payload: Some(pb::guest_to_host::Payload::ManualImeToggle(
                pb::ManualImeToggle { show: true },
            )),
        },
        pb::GuestToHost {
            payload: Some(pb::guest_to_host::Payload::OutputManagerState(
                pb::OutputManagerState { active: true },
            )),
        },
    ];
    for msg in &guest_msgs {
        let frame = encode_frame(msg);
        let mut off = 0;
        while off < frame.len() {
            stream.writable().await.unwrap();
            if let Ok(n) = stream.try_write(&frame[off..]) {
                off += n;
            }
        }
    }

    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(events.ime_active.load(Ordering::Acquire));
    assert!(events.ime_has_cursor.load(Ordering::Acquire));
    let (cx, cy, cw, ch) = events.ime_cursor_rect.lock().unwrap().expect("cursor rect");
    assert!((cx - 0.2).abs() < 1e-5);
    assert!((cy - 0.85).abs() < 1e-5);
    assert!((cw - 0.01).abs() < 1e-5);
    assert!((ch - 0.03).abs() < 1e-5);
    assert_eq!(events.ime_purpose.load(Ordering::Acquire), 7);
    assert!(events.idle_inhibited.load(Ordering::Acquire));
    assert!(output_mgr_active.load(Ordering::Acquire));
    assert_eq!(*events.manual_toggle.lock().unwrap(), Some(true));
    assert_eq!(
        *events.clipboard.lock().unwrap(),
        Some(("text/plain;charset=utf-8".into(), b"hello".to_vec()))
    );

    bridge.send_ime_commit(String::new(), "你好".into(), true, 1, 0);
    let mut len_buf = [0u8; 4];
    let mut off = 0;
    while off < 4 {
        stream.readable().await.unwrap();
        if let Ok(n) = stream.try_read(&mut len_buf[off..]) {
            off += n;
        }
    }
    let body_len = u32::from_le_bytes(len_buf) as usize;
    let mut body = vec![0u8; body_len];
    let mut boff = 0;
    while boff < body_len {
        stream.readable().await.unwrap();
        if let Ok(n) = stream.try_read(&mut body[boff..]) {
            boff += n;
        }
    }
    let decoded = pb::HostToGuest::decode(&body[..]).expect("decode HostToGuest");
    match decoded.payload {
        Some(pb::host_to_guest::Payload::ImeUpdate(u)) => {
            assert_eq!(u.commit_text, "你好");
            assert!(u.clear_preedit);
            assert_eq!(u.delete_before_utf16, 1);
        }
        other => panic!("unexpected payload: {other:?}"),
    }

    drop(stream);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!events.ime_active.load(Ordering::Acquire));
    assert!(!events.idle_inhibited.load(Ordering::Acquire));
    assert!(!output_mgr_active.load(Ordering::Acquire));
    bridge.shutdown().await;
}

#[tokio::test]
async fn kms_server_suppresses_stale_orientation_frames_until_hotplug_modeset() {
    let dir = TestDir::new("kms-orient");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let backend = Arc::new(MockBackend {
        next_2d: AtomicU32::new(0x8000_0001),
        open_cbs: Mutex::new(HashMap::new()),
        uploaded_2d: Mutex::new(Vec::new()),
        submitted_scenes: Mutex::new(Vec::new()),
        on_frame_result: senders.frame_result_sender(),
        on_vblank: senders.vblank_notifier(),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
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

    let build_commit = |commit_id: u64, fb_id: u32, w: u32, h: u32| {
        let mut commit = vec![0u8; KMS_WIRE_COMMIT_HDR + KMS_WIRE_PLANE_SIZE];
        commit[0..8].copy_from_slice(&commit_id.to_le_bytes());
        commit[8..12].copy_from_slice(&1u32.to_le_bytes());
        commit[12..16].copy_from_slice(&KMS_COMMIT_FLAG_WANT_FLIP_EVENT.to_le_bytes());
        commit[16..20].copy_from_slice(&1u32.to_le_bytes());
        let p0 = KMS_WIRE_COMMIT_HDR;
        commit[p0..p0 + 4].copy_from_slice(&0u32.to_le_bytes());
        commit[p0 + 4..p0 + 8].copy_from_slice(&fb_id.to_le_bytes());
        commit[p0 + 16..p0 + 20].copy_from_slice(&(w << 16).to_le_bytes());
        commit[p0 + 20..p0 + 24].copy_from_slice(&(h << 16).to_le_bytes());
        commit[p0 + 32..p0 + 36].copy_from_slice(&w.to_le_bytes());
        commit[p0 + 36..p0 + 40].copy_from_slice(&h.to_le_bytes());
        commit[p0 + 48..p0 + 52].copy_from_slice(&0xffffu32.to_le_bytes());
        commit[p0 + 56..p0 + 60].copy_from_slice(&(-1i32).to_le_bytes());
        commit
    };

    let sock_path = kms_sock.clone();
    let sock = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect kms");
        let mut add_port = [0u8; 40];
        add_port[0..4].copy_from_slice(&10u32.to_le_bytes());
        add_port[4..8].copy_from_slice(&KMS_BUF_KIND_VIRTGPU_RES.to_le_bytes());
        add_port[8..12].copy_from_slice(&0x100u32.to_le_bytes());
        add_port[12..16].copy_from_slice(&1080u32.to_le_bytes());
        add_port[16..20].copy_from_slice(&2400u32.to_le_bytes());
        add_port[20..24].copy_from_slice(&DRM_FORMAT_ABGR8888.to_le_bytes());
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 1, &add_port, &[])
                .0
                .flags,
            0
        );

        let mut add_land = [0u8; 40];
        add_land[0..4].copy_from_slice(&20u32.to_le_bytes());
        add_land[4..8].copy_from_slice(&KMS_BUF_KIND_VIRTGPU_RES.to_le_bytes());
        add_land[8..12].copy_from_slice(&0x200u32.to_le_bytes());
        add_land[12..16].copy_from_slice(&2400u32.to_le_bytes());
        add_land[16..20].copy_from_slice(&1080u32.to_le_bytes());
        add_land[20..24].copy_from_slice(&DRM_FORMAT_ABGR8888.to_le_bytes());
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 2, &add_land, &[])
                .0
                .flags,
            0
        );

        let commit = build_commit(1, 10, 1080, 2400);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 3, &commit, &[])
                .0
                .flags,
            0
        );
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("flip 1");
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_FLIP_COMPLETE
        );
        sock
    })
    .await
    .unwrap();
    assert!(events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 1);

    // Rotate to landscape: stale portrait buffer must NOT be resubmitted or mark presented.
    server.update_configure(
        KmsDisplayConfig {
            width: 2400,
            height: 1080,
            refresh_mhz: 120_000,
            scale: 2.0,
            phys_width_mm: 155,
            phys_height_mm: 70,
        },
        true,
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 1);

    let sock = tokio::task::spawn_blocking(move || {
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("display changed");
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_DISPLAY_CHANGED
        );

        // Stale portrait commit before guest completes modeset must be paced, not presented.
        let stale = build_commit(2, 10, 1080, 2400);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 4, &stale, &[])
                .0
                .flags,
            0
        );
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("paced flip 2");
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_FLIP_COMPLETE
        );
        sock
    })
    .await
    .unwrap();
    assert!(!events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 1);

    // Matching landscape commit lifts the mode-match gate and presents immediately.
    let _sock = tokio::task::spawn_blocking(move || {
        let land = build_commit(3, 20, 2400, 1080);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 5, &land, &[])
                .0
                .flags,
            0
        );
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("flip 3");
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_FLIP_COMPLETE
        );
        sock
    })
    .await
    .unwrap();
    assert!(events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 2);
    server.shutdown().await;
}

#[tokio::test]
async fn kms_server_detached_paces_at_low_rate_and_wakes_immediately_on_attach() {
    let dir = TestDir::new("kms-detached-pace");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let backend = Arc::new(MockBackend {
        next_2d: AtomicU32::new(0x8000_0001),
        open_cbs: Mutex::new(HashMap::new()),
        uploaded_2d: Mutex::new(Vec::new()),
        submitted_scenes: Mutex::new(Vec::new()),
        on_frame_result: senders.frame_result_sender(),
        on_vblank: senders.vblank_notifier(),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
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

    // Server starts detached: an atomic commit must pace at DETACHED_PACE_PERIOD (~250ms),
    // not 120 Hz (8.3ms), and re-attaching must wake the pending paced flip immediately.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let sock_path = kms_sock.clone();
    let sock = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect kms");
        let mut add = [0u8; 40];
        add[0..4].copy_from_slice(&10u32.to_le_bytes());
        add[4..8].copy_from_slice(&KMS_BUF_KIND_VIRTGPU_RES.to_le_bytes());
        add[8..12].copy_from_slice(&0x300u32.to_le_bytes());
        add[12..16].copy_from_slice(&1080u32.to_le_bytes());
        add[16..20].copy_from_slice(&2400u32.to_le_bytes());
        add[20..24].copy_from_slice(&DRM_FORMAT_ABGR8888.to_le_bytes());
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 1, &add, &[])
                .0
                .flags,
            0
        );

        let mut commit = vec![0u8; KMS_WIRE_COMMIT_HDR + KMS_WIRE_PLANE_SIZE];
        commit[0..8].copy_from_slice(&1u64.to_le_bytes());
        commit[8..12].copy_from_slice(&1u32.to_le_bytes());
        commit[12..16].copy_from_slice(&KMS_COMMIT_FLAG_WANT_FLIP_EVENT.to_le_bytes());
        commit[16..20].copy_from_slice(&1u32.to_le_bytes());
        let p0 = KMS_WIRE_COMMIT_HDR;
        commit[p0 + 4..p0 + 8].copy_from_slice(&10u32.to_le_bytes());
        commit[p0 + 16..p0 + 20].copy_from_slice(&(1080u32 << 16).to_le_bytes());
        commit[p0 + 20..p0 + 24].copy_from_slice(&(2400u32 << 16).to_le_bytes());
        commit[p0 + 32..p0 + 36].copy_from_slice(&1080u32.to_le_bytes());
        commit[p0 + 36..p0 + 40].copy_from_slice(&2400u32.to_le_bytes());
        commit[p0 + 48..p0 + 52].copy_from_slice(&0xffffu32.to_le_bytes());
        commit[p0 + 56..p0 + 60].copy_from_slice(&(-1i32).to_le_bytes());

        let t0 = std::time::Instant::now();
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 2, &commit, &[])
                .0
                .flags,
            0
        );
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("detached flip 1");
        let dt = t0.elapsed();
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_FLIP_COMPLETE
        );
        assert!(
            dt >= Duration::from_millis(180),
            "detached flip fired too fast ({dt:?}); expected ~250ms pacing"
        );

        // Second detached commit: caller will re-attach after 30ms and expect immediate wake.
        commit[0..8].copy_from_slice(&2u64.to_le_bytes());
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 3, &commit, &[])
                .0
                .flags,
            0
        );
        sock
    })
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(30)).await;
    let t_attach = std::time::Instant::now();
    server.set_attached(true);

    let wake_dt = tokio::task::spawn_blocking(move || {
        let mut ev_buf = vec![0u8; 4096];
        // Consume DISPLAY_CHANGED and FLIP_COMPLETE in whichever order they arrive.
        let mut got_flip = false;
        while !got_flip {
            let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("post-attach ev");
            if decode_header(&ev_buf[..n]).unwrap().0.op == KMS_EVENT_FLIP_COMPLETE {
                got_flip = true;
            }
        }
        t_attach.elapsed()
    })
    .await
    .unwrap();
    assert!(
        wake_dt < Duration::from_millis(120),
        "re-attach did not wake detached paced flip promptly ({wake_dt:?})"
    );
    server.shutdown().await;
}

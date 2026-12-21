//! Host tests for incremental dumb-FB `DIRTY_FB` ring-slot damage accumulation and sub-rect upload.

use std::io::Write;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_media::seqpacket::connect_seqpacket as connect_client;
use zerocopy::IntoBytes;

use crate::bridge::{AslComposeLayer, DisplayBackend, FrameResult, ShmFdSource, ShmUploadError};
use crate::pixel::{DRM_FORMAT_XRGB8888, DmabufFormatSet, PixelRect};

use super::protocol::*;
use super::server::{ControlMsg, KmsDisplayConfig, KmsEvents, KmsServer};
use super::state::ServerState;
use super::tests::{
    RecordedEvents, TestDir, make_add_fb, make_single_plane_commit, recv_packet_blocking,
    send_rpc_and_recv,
};

type RecordedScene = (u64, Vec<(u32, Option<PixelRect>)>);

struct RecordingBackend {
    next_2d: AtomicU32,
    uploads: Mutex<Vec<(u32, PixelRect)>>,
    scenes: Mutex<Vec<RecordedScene>>,
    auto_present: Option<Arc<dyn Fn(FrameResult) + Send + Sync>>,
}

impl RecordingBackend {
    fn manual() -> Arc<Self> {
        Arc::new(Self {
            next_2d: AtomicU32::new(0x8000_0001),
            uploads: Mutex::new(Vec::new()),
            scenes: Mutex::new(Vec::new()),
            auto_present: None,
        })
    }

    fn with_present(on_frame_result: Arc<dyn Fn(FrameResult) + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            next_2d: AtomicU32::new(0x8000_0001),
            uploads: Mutex::new(Vec::new()),
            scenes: Mutex::new(Vec::new()),
            auto_present: Some(on_frame_result),
        })
    }
}

impl DisplayBackend for RecordingBackend {
    fn create_2d_buffer(&self, _width: i32, _height: i32, _drm_fourcc: u32) -> Option<u32> {
        Some(self.next_2d.fetch_add(1, Ordering::Relaxed))
    }

    fn upload_2d_buffer(
        &self,
        cb_handle: u32,
        rect: PixelRect,
        _source: ShmFdSource<'_>,
    ) -> Result<(), ShmUploadError> {
        self.uploads.lock().unwrap().push((cb_handle, rect));
        Ok(())
    }

    fn open_color_buffer(&self, _cb_handle: u32) -> bool {
        true
    }

    fn close_color_buffer(&self, _cb_handle: u32) {}

    fn submit_scene(&self, seq: u64, layers: Vec<AslComposeLayer>) {
        let recorded: Vec<(u32, Option<PixelRect>)> = layers
            .iter()
            .map(|l| (l.cb_handle, l.damage_rect))
            .collect();
        self.scenes.lock().unwrap().push((seq, recorded));
        if seq != 0
            && let Some(cb) = &self.auto_present
        {
            cb(FrameResult::Presented {
                seq,
                vsync_time_ns: 1_000_000,
                present_fence: None,
            });
        }
    }

    fn request_vblank(&self) {}
}

fn make_dumb_file(dir: &TestDir, w: usize, h: usize) -> std::fs::File {
    let path = dir.0.join("dumb.bin");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .expect("create dumb file");
    file.write_all(&vec![0u8; w * h * 4]).unwrap();
    file
}

fn encode_dirty_fb(fb_id: u32, rects: &[KmsWireRect]) -> Vec<u8> {
    let hdr = KmsDirtyFbHeader {
        fb_id,
        num_rects: rects.len() as u32,
    };
    let mut out = Vec::with_capacity(KMS_WIRE_DIRTY_FB_HDR + rects.len() * KMS_WIRE_RECT_SIZE);
    out.extend_from_slice(hdr.as_bytes());
    for r in rects {
        out.extend_from_slice(r.as_bytes());
    }
    out
}

#[tokio::test]
async fn dirty_fb_uploads_accumulated_subrects_and_preserves_skipped_damage() {
    let dir = TestDir::new("dirty-fb-state");
    let backend = RecordingBackend::manual();
    let events = Arc::new(RecordedEvents::default());
    let mut state = ServerState::new(
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        events as Arc<dyn KmsEvents>,
        KmsDisplayConfig {
            width: 200,
            height: 100,
            refresh_mhz: 60_000,
            scale: 1.0,
            phys_width_mm: 100,
            phys_height_mm: 50,
        },
        vec![DRM_FORMAT_XRGB8888],
    );

    let pace_sleep = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(pace_sleep);
    state
        .handle_control(ControlMsg::SetAttached(true), None, &mut pace_sleep)
        .await;

    let dumb_file = make_dumb_file(&dir, 200, 100);
    let add = make_add_fb(
        1,
        KMS_BUF_KIND_DUMB,
        0,
        200,
        100,
        DRM_FORMAT_XRGB8888,
        200 * 4,
    );
    assert_eq!(state.handle_add_fb(add, vec![dumb_file.into()]), 0);

    // Initial commit allocates slot 0 (0x8000_0001) and uploads full 200x100.
    let commit_bytes = make_single_plane_commit(1, 1, 200, 100);
    let commit_req = decode_atomic_commit(&commit_bytes).expect("decode commit");
    let (prepared, _) = state
        .prepare_atomic_commit(commit_req, &[])
        .expect("prepare commit");
    state.submit_prepared(prepared.unwrap(), &mut pace_sleep);
    let seq1 = backend.scenes.lock().unwrap().last().unwrap().0;
    state
        .handle_frame_result(
            FrameResult::Presented {
                seq: seq1,
                vsync_time_ns: 1_000,
                present_fence: None,
            },
            None,
            &mut pace_sleep,
        )
        .await;

    // Dirty 1: allocates slot 1 (0x8000_0002), uploading full 200x100 for its first use, while
    // layer damage reports only Dirty 1 (10..30, 20..40).
    assert_eq!(
        state.handle_dirty_fb(&DirtyFbRequest {
            fb_id: 1,
            rects: vec![KmsWireRect {
                x1: 10,
                y1: 20,
                x2: 30,
                y2: 40,
            }],
        }),
        0
    );
    let seq2 = backend.scenes.lock().unwrap().last().unwrap().0;
    state
        .handle_frame_result(
            FrameResult::Presented {
                seq: seq2,
                vsync_time_ns: 2_000,
                present_fence: None,
            },
            None,
            &mut pace_sleep,
        )
        .await;

    // Dirty 2: reuses unpinned slot 0 (0x8000_0001) instead of allocating slot 2; uploads only
    // union(Dirty 1, Dirty 2) = (10..60, 20..55), layer damage = Dirty 2 (40..60, 35..55).
    assert_eq!(
        state.handle_dirty_fb(&DirtyFbRequest {
            fb_id: 1,
            rects: vec![KmsWireRect {
                x1: 40,
                y1: 35,
                x2: 60,
                y2: 55,
            }],
        }),
        0
    );
    let seq3 = backend.scenes.lock().unwrap().last().unwrap().0;
    state
        .handle_frame_result(
            FrameResult::Presented {
                seq: seq3,
                vsync_time_ns: 3_000,
                present_fence: None,
            },
            None,
            &mut pace_sleep,
        )
        .await;

    // Out-of-bounds clip is a complete no-op (no upload, no scene submit).
    assert_eq!(
        state.handle_dirty_fb(&DirtyFbRequest {
            fb_id: 1,
            rects: vec![KmsWireRect {
                x1: 250,
                y1: 120,
                x2: 300,
                y2: 140,
            }],
        }),
        0
    );

    // Skipped Dirty 3 while detached must still accumulate into every allocated ring slot.
    state
        .handle_control(ControlMsg::SetAttached(false), None, &mut pace_sleep)
        .await;
    assert_eq!(
        state.handle_dirty_fb(&DirtyFbRequest {
            fb_id: 1,
            rects: vec![KmsWireRect {
                x1: 100,
                y1: 10,
                x2: 120,
                y2: 20,
            }],
        }),
        0
    );

    // Re-attach and send Dirty 4: slot 1 uploads union(Dirty 2, Dirty 3, Dirty 4);
    // SurfaceFlinger layer damage is union(Dirty 3, Dirty 4).
    state
        .handle_control(ControlMsg::SetAttached(true), None, &mut pace_sleep)
        .await;
    assert_eq!(
        state.handle_dirty_fb(&DirtyFbRequest {
            fb_id: 1,
            rects: vec![KmsWireRect {
                x1: 130,
                y1: 70,
                x2: 150,
                y2: 80,
            }],
        }),
        0
    );
    let seq4 = backend.scenes.lock().unwrap().last().unwrap().0;
    state
        .handle_frame_result(
            FrameResult::Presented {
                seq: seq4,
                vsync_time_ns: 4_000,
                present_fence: None,
            },
            None,
            &mut pace_sleep,
        )
        .await;

    // Empty rects list marks full FB dirty and clears layer damage to None (full-layer).
    assert_eq!(
        state.handle_dirty_fb(&DirtyFbRequest {
            fb_id: 1,
            rects: Vec::new(),
        }),
        0
    );

    let full = PixelRect {
        x: 0,
        y: 0,
        width: 200,
        height: 100,
    };
    assert_eq!(
        *backend.uploads.lock().unwrap(),
        vec![
            (0x8000_0001, full),
            (0x8000_0002, full),
            (
                0x8000_0001,
                PixelRect {
                    x: 10,
                    y: 20,
                    width: 50,
                    height: 35,
                },
            ),
            (
                0x8000_0002,
                PixelRect {
                    x: 40,
                    y: 10,
                    width: 110,
                    height: 70,
                },
            ),
            (0x8000_0001, full),
        ]
    );

    // Steady-state double-buffering allocated only 2 AHBs (not 4).
    assert_eq!(backend.next_2d.load(Ordering::Relaxed), 0x8000_0003);

    let non_redraw: Vec<_> = backend
        .scenes
        .lock()
        .unwrap()
        .iter()
        .filter(|(seq, _)| *seq != 0)
        .map(|(_, layers)| layers.clone())
        .collect();
    assert_eq!(
        non_redraw,
        vec![
            vec![(0x8000_0001, None)],
            vec![(
                0x8000_0002,
                Some(PixelRect {
                    x: 10,
                    y: 20,
                    width: 20,
                    height: 20,
                }),
            )],
            vec![(
                0x8000_0001,
                Some(PixelRect {
                    x: 40,
                    y: 35,
                    width: 20,
                    height: 20,
                }),
            )],
            vec![(
                0x8000_0002,
                Some(PixelRect {
                    x: 100,
                    y: 10,
                    width: 50,
                    height: 70,
                }),
            )],
            vec![(0x8000_0001, None)],
        ]
    );
}

#[tokio::test]
async fn dirty_fb_wire_rpc_roundtrip_forwards_subrect_damage() {
    let dir = TestDir::new("dirty-fb-wire");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let backend = RecordingBackend::with_present(senders.frame_result_sender());
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        events as Arc<dyn KmsEvents>,
        KmsDisplayConfig {
            width: 128,
            height: 64,
            refresh_mhz: 60_000,
            scale: 1.0,
            phys_width_mm: 64,
            phys_height_mm: 32,
        },
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");

    server.set_attached(true);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let dumb_file = make_dumb_file(&dir, 128, 64);

    tokio::task::spawn_blocking(move || {
        let sock = connect_client(&kms_sock).expect("connect kms");
        let add = make_add_fb(
            1,
            KMS_BUF_KIND_DUMB,
            0,
            128,
            64,
            DRM_FORMAT_XRGB8888,
            128 * 4,
        );
        assert_eq!(
            send_rpc_and_recv(
                &sock,
                KMS_OP_ADD_FB,
                1,
                add.as_bytes(),
                &[dumb_file.as_fd()]
            )
            .0
            .flags,
            0
        );
        let commit = make_single_plane_commit(1, 1, 128, 64);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 2, &commit, &[])
                .0
                .flags,
            0
        );
        let mut ev = vec![0u8; 4096];
        let _ = recv_packet_blocking(sock.as_fd(), &mut ev).expect("flip 1");

        let dirty = encode_dirty_fb(
            1,
            &[KmsWireRect {
                x1: 8,
                y1: 12,
                x2: 40,
                y2: 28,
            }],
        );
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_DIRTY_FB, 3, &dirty, &[])
                .0
                .flags,
            0
        );
    })
    .await
    .unwrap();

    let scenes = backend.scenes.lock().unwrap().clone();
    assert_eq!(scenes.len(), 2);
    assert_eq!(
        scenes[1].1,
        vec![(
            0x8000_0002,
            Some(PixelRect {
                x: 8,
                y: 12,
                width: 32,
                height: 16,
            }),
        )]
    );
    server.shutdown().await;
}

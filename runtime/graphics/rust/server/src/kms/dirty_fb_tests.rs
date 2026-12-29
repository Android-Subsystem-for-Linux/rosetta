//! Host test for incremental dumb-FB `DIRTY_FB` slot damage accumulation and sub-rect upload.

use std::sync::{Arc, Mutex, atomic::AtomicU32, atomic::Ordering};
use std::{io::Write, time::Duration};

use crate::bridge::{AslComposeLayer, FrameResult, GraphicsBackend, ShmFdSource, ShmUploadError};
use crate::pixel::{DRM_FORMAT_XRGB8888, PixelRect};

use super::protocol::{DirtyFbRequest, KMS_BUF_KIND_DUMB, KmsWireRect, decode_atomic_commit};
use super::server::{ControlMsg::SetAttached, KmsDisplayConfig, KmsEvents};
use super::state::ServerState;
use super::tests::{RecordedEvents, TestDir, make_add_fb, make_single_plane_commit};

#[derive(Default)]
struct Backend(AtomicU32, Mutex<Vec<(u32, PixelRect, Option<PixelRect>)>>);

impl GraphicsBackend for Backend {
    fn create_2d_buffer(&self, _: i32, _: i32, _: u32) -> Option<u32> {
        Some(self.0.fetch_add(1, Ordering::Relaxed) + 1)
    }
    fn upload_2d_buffer(
        &self,
        cb: u32,
        rect: PixelRect,
        _: ShmFdSource<'_>,
    ) -> Result<(), ShmUploadError> {
        self.1.lock().unwrap().push((cb, rect, None));
        Ok(())
    }
    fn open_color_buffer(&self, _: u32) -> bool {
        true
    }
    fn close_color_buffer(&self, _: u32) {}
    fn submit_scene(
        &self,
        seq: u64,
        _kms_width: u32,
        _kms_height: u32,
        layers: Vec<AslComposeLayer>,
    ) {
        if seq != 0 {
            let mut log = self.1.lock().unwrap();
            let last = log.last_mut().expect("upload precedes submit_scene");
            assert_eq!(last.0, layers[0].cb_handle);
            last.2 = layers[0].damage_rect;
        }
    }
    fn request_vblank(&self) {}
}

#[tokio::test]
async fn dirty_fb_uploads_accumulated_subrects_and_preserves_skipped_damage() {
    let dir = TestDir::new("dirty-fb-state");
    let b = Arc::new(Backend::default());
    let cfg = KmsDisplayConfig {
        width: 200,
        height: 100,
        refresh_mhz: 60_000,
        scale: 1.0,
        phys_width_mm: 100,
        phys_height_mm: 50,
    };
    let ev: Arc<dyn KmsEvents> = Arc::new(RecordedEvents::default());
    let mut s = ServerState::new(b.clone(), ev, cfg, vec![DRM_FORMAT_XRGB8888]);
    let pace = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(pace);
    let p = &mut pace;
    s.handle_control(SetAttached(true), None, p).await;

    let mut dumb = std::fs::File::create_new(dir.0.join("dumb.bin")).unwrap();
    dumb.write_all(&vec![0u8; 200 * 100 * 4]).unwrap();
    let add = make_add_fb(1, KMS_BUF_KIND_DUMB, 0, 200, 100, DRM_FORMAT_XRGB8888, 800);
    assert_eq!(s.handle_add_fb(add, vec![dumb.into()]), 0);

    let req = |r: Option<(i32, i32, i32, i32)>| DirtyFbRequest {
        fb_id: 1,
        rects: r
            .map(|(x1, y1, x2, y2)| KmsWireRect { x1, y1, x2, y2 })
            .into_iter()
            .collect(),
    };
    let ack = |seq| FrameResult::Presented {
        seq,
        vsync_time_ns: seq * 1_000,
        present_fence: None,
    };

    let commit = decode_atomic_commit(&make_single_plane_commit(1, 1, 200, 100)).unwrap();
    let (prepared, _) = s.prepare_atomic_commit(commit, &[]).unwrap();
    s.submit_prepared(prepared.unwrap(), p);
    s.handle_frame_result(ack(1), None, p).await;

    // Dirty 1 allocates slot 1 (full); Dirty 2 reuses slot 0 (union); OOB clip is a no-op.
    for (seq, r) in [(2, (10, 20, 30, 40)), (3, (40, 35, 60, 55))] {
        assert_eq!(s.handle_dirty_fb(&req(Some(r))), 0);
        s.handle_frame_result(ack(seq), None, p).await;
    }
    assert_eq!(s.handle_dirty_fb(&req(Some((250, 120, 300, 140)))), 0);

    // Skipped Dirty 3 while detached accumulates into slots and layer damage for Dirty 4.
    s.handle_control(SetAttached(false), None, p).await;
    assert_eq!(s.handle_dirty_fb(&req(Some((100, 10, 120, 20)))), 0);
    s.handle_control(SetAttached(true), None, p).await;
    assert_eq!(s.handle_dirty_fb(&req(Some((130, 70, 150, 80)))), 0);
    s.handle_frame_result(ack(4), None, p).await;
    assert_eq!(s.handle_dirty_fb(&req(None)), 0);

    let px = |x, y, width, height| PixelRect {
        x,
        y,
        width,
        height,
    };
    let full = px(0, 0, 200, 100);
    assert_eq!(b.0.load(Ordering::Relaxed), 2);
    assert_eq!(
        *b.1.lock().unwrap(),
        [
            (1, full, None),
            (2, full, Some(px(10, 20, 20, 20))),
            (1, px(10, 20, 50, 35), Some(px(40, 35, 20, 20))),
            (2, px(40, 10, 110, 70), Some(px(100, 10, 50, 70))),
            (1, full, None),
        ]
    );
}

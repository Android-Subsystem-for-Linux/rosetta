use super::*;

#[test]
fn clamped_viewport_enforces_zoom_and_pan_bounds() {
    assert_eq!(
        DisplayViewport::clamped(0.5, 0.3, 0.0),
        DisplayViewport::default()
    );
    // At 1.0x zoom horizontal pan collapses to 0, while vertical IME pan stays permitted.
    let ime_pan = DisplayViewport::clamped(1.0005, 0.2, 0.35);
    assert_eq!(ime_pan.zoom, MIN_ZOOM);
    assert_eq!(ime_pan.pan_x, 0.0);
    assert!((ime_pan.pan_y - 0.35).abs() < 1e-6);
    assert!(!ime_pan.is_identity());

    let vp = DisplayViewport::clamped(2.0, 0.9, -0.5);
    assert_eq!(vp.zoom, 2.0);
    assert!((vp.pan_x - 0.5).abs() < 1e-6);
    assert_eq!(vp.pan_y, 0.0);
    assert_eq!(DisplayViewport::clamped(9.0, 1.0, 2.0).zoom, MAX_ZOOM);
    assert!((DisplayViewport::clamped(9.0, 1.0, 2.0).pan_y - MAX_PAN_Y).abs() < 1e-6);
}

#[test]
fn transform_layer_shifts_fullscreen_and_cursor_layers_up_at_1x_ime_pan() {
    let vp = DisplayViewport::clamped(1.0, 0.0, 0.35);
    let full = LayerGeometry {
        dst_left: 0,
        dst_top: 0,
        dst_right: 1080,
        dst_bottom: 2400,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 1080.0,
        src_bottom: 2400.0,
    };
    let out = transform_layer(full, 1080, 2400, 1080, 2400, vp).expect("visible desktop");
    assert_eq!(
        (out.dst_left, out.dst_top, out.dst_right, out.dst_bottom),
        (0, 0, 1080, 1560)
    );
    assert!((out.src_top - 840.0).abs() < 1e-3);
    assert!((out.src_bottom - 2400.0).abs() < 1e-3);

    // Hardware cursor near bottom moves up by the exact same 840px shift.
    let cursor = LayerGeometry {
        dst_left: 500,
        dst_top: 2000,
        dst_right: 564,
        dst_bottom: 2064,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 64.0,
        src_bottom: 64.0,
    };
    let shifted_cursor =
        transform_layer(cursor, 1080, 2400, 1080, 2400, vp).expect("visible cursor");
    assert_eq!(
        (
            shifted_cursor.dst_left,
            shifted_cursor.dst_top,
            shifted_cursor.dst_right,
            shifted_cursor.dst_bottom
        ),
        (500, 1160, 564, 1224)
    );

    // Layer wholly above the crop top (y=840) is culled cleanly.
    let top_bar = LayerGeometry {
        dst_left: 0,
        dst_top: 0,
        dst_right: 1080,
        dst_bottom: 100,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 1080.0,
        src_bottom: 100.0,
    };
    assert!(transform_layer(top_bar, 1080, 2400, 1080, 2400, vp).is_none());
}

#[test]
fn transform_layer_crops_textured_fullscreen_layer_at_2x_center() {
    let full = LayerGeometry {
        dst_left: 0,
        dst_top: 0,
        dst_right: 1000,
        dst_bottom: 2000,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 1000.0,
        src_bottom: 2000.0,
    };
    let vp = DisplayViewport::clamped(2.0, 0.25, 0.25);
    let out = transform_layer(full, 1000, 2000, 1000, 2000, vp).expect("visible");
    assert_eq!(
        (out.dst_left, out.dst_top, out.dst_right, out.dst_bottom),
        (0, 0, 1000, 2000)
    );
    assert!((out.src_left - 250.0).abs() < 1e-3);
    assert!((out.src_top - 500.0).abs() < 1e-3);
    assert!((out.src_right - 750.0).abs() < 1e-3);
    assert!((out.src_bottom - 1500.0).abs() < 1e-3);
}

#[test]
fn transform_layer_culls_offscreen_and_keeps_adjacent_tiles_seamless() {
    let vp = DisplayViewport::clamped(2.0, 0.25, 0.0);
    let offscreen = LayerGeometry {
        dst_left: 0,
        dst_top: 0,
        dst_right: 200,
        dst_bottom: 200,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 200.0,
        src_bottom: 200.0,
    };
    assert!(transform_layer(offscreen, 1000, 1000, 1000, 1000, vp).is_none());

    let left_tile = LayerGeometry {
        dst_left: 200,
        dst_top: 0,
        dst_right: 500,
        dst_bottom: 500,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 300.0,
        src_bottom: 500.0,
    };
    let right_tile = LayerGeometry {
        dst_left: 500,
        dst_top: 0,
        dst_right: 800,
        dst_bottom: 500,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 300.0,
        src_bottom: 500.0,
    };
    let l = transform_layer(left_tile, 1000, 1000, 1000, 1000, vp).expect("left");
    let r = transform_layer(right_tile, 1000, 1000, 1000, 1000, vp).expect("right");
    assert_eq!(l.dst_left, 0);
    assert_eq!(l.dst_right, r.dst_left);
    assert_eq!(r.dst_right, 1000);
    assert!((l.src_left - 50.0).abs() < 1e-3);
    assert!((r.src_right - 250.0).abs() < 1e-3);
}

#[test]
fn clip_layer_to_bounds_crops_source_and_culls_offscreen() {
    // A 200x100 layer dragged halfway past the left edge: dst=[-100..100, 0..100].
    let geom = LayerGeometry {
        dst_left: -100,
        dst_top: 0,
        dst_right: 100,
        dst_bottom: 100,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 200.0,
        src_bottom: 100.0,
    };
    let out = clip_layer_to_bounds(geom, 800, 600).expect("partially visible");
    assert_eq!(
        (out.dst_left, out.dst_top, out.dst_right, out.dst_bottom),
        (0, 0, 100, 100)
    );
    assert!((out.src_left - 100.0).abs() < 1e-3);
    assert!((out.src_top - 0.0).abs() < 1e-3);
    assert!((out.src_right - 200.0).abs() < 1e-3);
    assert!((out.src_bottom - 100.0).abs() < 1e-3);

    let off = LayerGeometry {
        dst_left: 800,
        dst_top: 0,
        dst_right: 1000,
        dst_bottom: 100,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 200.0,
        src_bottom: 100.0,
    };
    assert!(clip_layer_to_bounds(off, 800, 600).is_none());
}

#[test]
fn apply_external_crop_restricts_coded_buffer_to_active_crop_rect() {
    // 1080p decoded video in 1920x1088 coded AHB: full-buffer layer source clamps to [0..1920, 0..1080].
    let full = apply_external_crop((0.0, 0.0, 1920.0, 1088.0), [0, 0, 1920, 1080], 1920, 1088);
    assert_eq!(full, (0.0, 0.0, 1920.0, 1080.0));

    // Sub-rect overlapping bottom padding is clamped inside the active crop.
    let sub = apply_external_crop(
        (100.0, 500.0, 1800.0, 1088.0),
        [0, 0, 1920, 1080],
        1920,
        1088,
    );
    assert_eq!(sub, (100.0, 500.0, 1800.0, 1080.0));

    // Non-zero crop origin is preserved for full-buffer sources.
    let offset = apply_external_crop((0.0, 0.0, 1920.0, 1088.0), [16, 8, 1904, 1080], 1920, 1088);
    assert_eq!(offset, (16.0, 8.0, 1904.0, 1080.0));

    // Invalid empty crop leaves source rect untouched.
    let invalid = apply_external_crop((0.0, 0.0, 1920.0, 1088.0), [0, 0, 0, 0], 1920, 1088);
    assert_eq!(invalid, (0.0, 0.0, 1920.0, 1088.0));

    let mut layer = make_layer(0, (0, 0, 1920, 1080), (0.0, 0.0, 1920.0, 1088.0), None);
    layer.apply_crop([16, 8, 1904, 1080], 1920, 1088);
    assert_eq!(
        (
            layer.src_left,
            layer.src_top,
            layer.src_right,
            layer.src_bottom
        ),
        (16.0, 8.0, 1904.0, 1080.0)
    );
}

fn make_layer(
    plane_id: u32,
    dst: (i32, i32, i32, i32),
    src: (f32, f32, f32, f32),
    damage_rect: Option<crate::pixel::PixelRect>,
) -> AslComposeLayer {
    AslComposeLayer {
        plane_id,
        cb_handle: plane_id + 1,
        dst_left: dst.0,
        dst_top: dst.1,
        dst_right: dst.2,
        dst_bottom: dst.3,
        src_left: src.0,
        src_top: src.1,
        src_right: src.2,
        src_bottom: src.3,
        blend_mode: crate::bridge::ASL_BLEND_NONE,
        alpha: 1.0,
        drm_fourcc: crate::pixel::DRM_FORMAT_ABGR8888,
        dataspace: 0,
        damage_rect,
        #[cfg(unix)]
        acquire_fence: None,
    }
}

#[test]
fn apply_viewport_layers_hwc_scaling_preserves_unclipped_damage_and_clips_overhang() {
    let dmg = crate::pixel::PixelRect {
        x: 100,
        y: 200,
        width: 80,
        height: 40,
    };
    let primary = make_layer(0, (0, 0, 1920, 1080), (0.0, 0.0, 1920.0, 1080.0), Some(dmg));
    let cursor = make_layer(
        3,
        (1900, 1060, 1964, 1124),
        (0.0, 0.0, 64.0, 64.0),
        Some(crate::pixel::PixelRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        }),
    );
    let offscreen = make_layer(2, (1920, 0, 2000, 100), (0.0, 0.0, 80.0, 100.0), None);

    // 1080p Fit on a 4K external surface with identity viewport.
    let scaled = apply_viewport_layers(
        vec![primary, cursor, offscreen],
        1920,
        1080,
        3840,
        2160,
        DisplayViewport::default(),
    );
    assert_eq!(scaled.len(), 2);

    // Primary is unclipped in CRTC space -> dst scales 2x and buffer-space damage_rect is kept.
    let p = &scaled[0];
    assert_eq!(
        (p.dst_left, p.dst_top, p.dst_right, p.dst_bottom),
        (0, 0, 3840, 2160)
    );
    assert_eq!(
        (p.src_left, p.src_top, p.src_right, p.src_bottom),
        (0.0, 0.0, 1920.0, 1080.0)
    );
    assert_eq!(p.damage_rect, Some(dmg));

    // Overhanging cursor is clipped in CRTC space before scaling -> src cropped, damage cleared.
    let c = &scaled[1];
    assert_eq!(
        (c.dst_left, c.dst_top, c.dst_right, c.dst_bottom),
        (3800, 2120, 3840, 2160)
    );
    assert!((c.src_right - 20.0).abs() < 1e-3 && (c.src_bottom - 20.0).abs() < 1e-3);
    assert_eq!(c.damage_rect, None);
}

#[test]
fn apply_viewport_layers_fractional_hwc_scaling_eliminates_1px_seams() {
    // Test 4:3 fractional scale (1080p -> 1440p) and non-uniform ultrawide (720p -> 3440x1440).
    for (kms_w, kms_h, surf_w, surf_h) in [(1920, 1080, 2560, 1440), (1280, 720, 3440, 1440)] {
        let cols = [0, kms_w / 5, kms_w / 3, (kms_w * 2) / 3, kms_w];
        let mut tiles = Vec::new();
        for (idx, win) in cols.windows(2).enumerate() {
            let w = (win[1] - win[0]) as f32;
            tiles.push(make_layer(
                idx as u32,
                (win[0], 0, win[1], kms_h),
                (0.0, 0.0, w, kms_h as f32),
                None,
            ));
        }
        let mapped = apply_viewport_layers(
            tiles,
            kms_w,
            kms_h,
            surf_w,
            surf_h,
            DisplayViewport::default(),
        );
        assert_eq!(mapped.len(), cols.len() - 1);
        assert_eq!(mapped[0].dst_left, 0);
        assert_eq!(mapped.last().unwrap().dst_right, surf_w);
        for pair in mapped.windows(2) {
            assert_eq!(
                pair[0].dst_right, pair[1].dst_left,
                "1px seam between adjacent tiles for {kms_w}x{kms_h} -> {surf_w}x{surf_h}"
            );
            assert_eq!((pair[0].dst_top, pair[0].dst_bottom), (0, surf_h));
        }
    }
}

#[test]
fn pending_scene_hot_switch_carries_per_frame_kms_dimensions() {
    use crate::vsync::PendingScene;

    let scene_1080p = PendingScene {
        frame_seq: 1,
        kms_width: 1920,
        kms_height: 1080,
        layers: vec![make_layer(
            0,
            (0, 0, 1920, 1080),
            (0.0, 0.0, 1920.0, 1080.0),
            None,
        )],
    };
    let scene_1440p = PendingScene {
        frame_seq: 2,
        kms_width: 2560,
        kms_height: 1440,
        layers: vec![make_layer(
            0,
            (0, 0, 2560, 1440),
            (0.0, 0.0, 2560.0, 1440.0),
            None,
        )],
    };

    for scene in [scene_1080p, scene_1440p] {
        let out = apply_viewport_layers(
            scene.layers,
            scene.kms_width,
            scene.kms_height,
            3840,
            2160,
            DisplayViewport::default(),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(
            (
                out[0].dst_left,
                out[0].dst_top,
                out[0].dst_right,
                out[0].dst_bottom
            ),
            (0, 0, 3840, 2160)
        );
    }
}

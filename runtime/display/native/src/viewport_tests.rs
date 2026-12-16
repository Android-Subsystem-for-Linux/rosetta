use super::*;

#[test]
fn clamped_viewport_enforces_zoom_and_pan_bounds() {
    assert_eq!(
        DisplayViewport::clamped(0.5, 0.3, 0.3),
        DisplayViewport::default()
    );
    assert_eq!(
        DisplayViewport::clamped(1.0005, 0.2, 0.2),
        DisplayViewport::default()
    );
    let vp = DisplayViewport::clamped(2.0, 0.9, -0.5);
    assert_eq!(vp.zoom, 2.0);
    assert!((vp.pan_x - 0.5).abs() < 1e-6);
    assert_eq!(vp.pan_y, 0.0);
    assert_eq!(DisplayViewport::clamped(9.0, 1.0, 1.0).zoom, MAX_ZOOM);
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
        transform: 0,
        is_textured: true,
    };
    let vp = DisplayViewport::clamped(2.0, 0.25, 0.25);
    let out = transform_layer(full, 1000, 2000, vp).expect("visible");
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
        transform: 0,
        is_textured: true,
    };
    assert!(transform_layer(offscreen, 1000, 1000, vp).is_none());

    let left_tile = LayerGeometry {
        dst_left: 200,
        dst_top: 0,
        dst_right: 500,
        dst_bottom: 500,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 300.0,
        src_bottom: 500.0,
        transform: 0,
        is_textured: true,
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
        transform: 0,
        is_textured: true,
    };
    let l = transform_layer(left_tile, 1000, 1000, vp).expect("left");
    let r = transform_layer(right_tile, 1000, 1000, vp).expect("right");
    assert_eq!(l.dst_left, 0);
    assert_eq!(l.dst_right, r.dst_left);
    assert_eq!(r.dst_right, 1000);
    assert!((l.src_left - 50.0).abs() < 1e-3);
    assert!((r.src_right - 250.0).abs() < 1e-3);
}

#[test]
fn clip_layer_to_bounds_handles_all_8_transforms_and_offscreen() {
    use crate::bridge::ROSETTA_TRANSFORM_NONE;
    struct ClipCase(u32, f32, f32, [f32; 4]);
    // A 200x100 destination dragged halfway past the left edge: dst=[-100..100, 0..100].
    // Visible dest normalized rect is u in [0.5..1.0], v in [0.0..1.0].
    let cases = [
        ClipCase(
            ROSETTA_TRANSFORM_NONE,
            200.0,
            100.0,
            [100.0, 0.0, 200.0, 100.0],
        ),
        ClipCase(
            ROSETTA_TRANSFORM_FLIP_H,
            200.0,
            100.0,
            [0.0, 0.0, 100.0, 100.0],
        ),
        ClipCase(
            ROSETTA_TRANSFORM_FLIP_V,
            200.0,
            100.0,
            [100.0, 0.0, 200.0, 100.0],
        ),
        ClipCase(
            ROSETTA_TRANSFORM_ROT_180,
            200.0,
            100.0,
            [0.0, 0.0, 100.0, 100.0],
        ),
        ClipCase(
            ROSETTA_TRANSFORM_ROT_90,
            100.0,
            200.0,
            [0.0, 0.0, 100.0, 100.0],
        ),
        ClipCase(
            ROSETTA_TRANSFORM_FLIP_H_ROT_90,
            100.0,
            200.0,
            [0.0, 0.0, 100.0, 100.0],
        ),
        ClipCase(
            ROSETTA_TRANSFORM_FLIP_V_ROT_90,
            100.0,
            200.0,
            [0.0, 100.0, 100.0, 200.0],
        ),
        ClipCase(
            ROSETTA_TRANSFORM_ROT_270,
            100.0,
            200.0,
            [0.0, 100.0, 100.0, 200.0],
        ),
    ];
    for ClipCase(transform, src_w, src_h, expected) in cases {
        let geom = LayerGeometry {
            dst_left: -100,
            dst_top: 0,
            dst_right: 100,
            dst_bottom: 100,
            src_left: 0.0,
            src_top: 0.0,
            src_right: src_w,
            src_bottom: src_h,
            transform,
            is_textured: true,
        };
        let out = clip_layer_to_bounds(geom, 800, 600).expect("partially visible");
        assert_eq!(
            (out.dst_left, out.dst_top, out.dst_right, out.dst_bottom),
            (0, 0, 100, 100)
        );
        let actual = [out.src_left, out.src_top, out.src_right, out.src_bottom];
        for (got, want) in actual.into_iter().zip(expected) {
            assert!(
                (got - want).abs() < 1e-3,
                "transform={transform} got={actual:?} want={expected:?}"
            );
        }
    }
    let off = LayerGeometry {
        dst_left: 800,
        dst_top: 0,
        dst_right: 1000,
        dst_bottom: 100,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 200.0,
        src_bottom: 100.0,
        transform: ROSETTA_TRANSFORM_NONE,
        is_textured: true,
    };
    assert!(clip_layer_to_bounds(off, 800, 600).is_none());
}

#[test]
fn cull_occluded_layers_collapses_fullscreen_over_desktop_to_single_layer() {
    use crate::bridge::{
        ADATASPACE_SRGB, HdrStaticMetadata, ROSETTA_BLEND_PREMULTIPLIED, ROSETTA_COMPOSE_DEVICE,
        ROSETTA_TRANSFORM_NONE,
    };
    let make = |cb: u32, l: i32, t: i32, r: i32, b: i32, opaque: bool| RosettaComposeLayer {
        plane_id: cb,
        cb_handle: cb,
        compose_mode: ROSETTA_COMPOSE_DEVICE,
        dst_left: l,
        dst_top: t,
        dst_right: r,
        dst_bottom: b,
        src_left: 0.0,
        src_top: 0.0,
        src_right: (r - l) as f32,
        src_bottom: (b - t) as f32,
        blend_mode: if opaque {
            ROSETTA_BLEND_NONE
        } else {
            ROSETTA_BLEND_PREMULTIPLIED
        },
        alpha: 1.0,
        color_r: 0,
        color_g: 0,
        color_b: 0,
        color_a: 255,
        transform: ROSETTA_TRANSFORM_NONE,
        drm_fourcc: 0,
        dataspace: ADATASPACE_SRGB,
        hdr_metadata: HdrStaticMetadata::default(),
        damage_rect: None,
        flags: 0,
        #[cfg(unix)]
        acquire_fence: None,
    };

    // Wallpaper + top waybar + floating window + fullscreen opaque 3D game above them.
    let layers = vec![
        make(1, 0, 0, 1080, 2400, true),
        make(2, 0, 0, 1080, 64, true),
        make(3, 100, 100, 900, 700, true),
        make(4, 0, 0, 1080, 2400, true),
    ];
    let (kept, covered) = cull_occluded_layers(layers, 1080, 2400);
    assert!(covered);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].cb_handle, 4);

    // Two split opaque panes + top bar together cover the entire screen and cull wallpaper.
    let tiled = vec![
        make(10, 0, 0, 1000, 800, true),     // wallpaper
        make(11, 0, 40, 500, 800, true),     // left pane
        make(12, 500, 40, 1000, 800, true),  // right pane
        make(13, 0, 0, 1000, 40, true),      // top bar
        make(14, 200, 200, 224, 224, false), // translucent cursor on top
    ];
    let (kept_tiled, covered_tiled) = cull_occluded_layers(tiled, 1000, 800);
    assert!(covered_tiled);
    let cbs: Vec<u32> = kept_tiled.iter().map(|l| l.cb_handle).collect();
    assert_eq!(cbs, vec![11, 12, 13, 14]);
}

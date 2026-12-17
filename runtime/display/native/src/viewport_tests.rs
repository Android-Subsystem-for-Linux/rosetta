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
    let l = transform_layer(left_tile, 1000, 1000, vp).expect("left");
    let r = transform_layer(right_tile, 1000, 1000, vp).expect("right");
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

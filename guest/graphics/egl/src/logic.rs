//! Pure-Rust EGL state and format helpers shared between `libasl.graphics.egl.so` and host unit tests.

pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR2101010: u32 = fourcc(b'A', b'B', b'3', b'0');
pub const DRM_FORMAT_XBGR2101010: u32 = fourcc(b'X', b'B', b'3', b'0');
pub const DRM_FORMAT_ABGR16161616F: u32 = fourcc(b'A', b'B', b'4', b'H');

pub const EGL_NONE: u32 = 0x3038;
pub const EGL_BAD_ATTRIBUTE: u32 = 0x3004;
pub const EGL_BAD_MATCH: u32 = 0x3009;
pub const EGL_BAD_PARAMETER: u32 = 0x300C;
pub const EGL_GL_COLORSPACE: u32 = 0x309D;
pub const EGL_GL_COLORSPACE_SRGB: u32 = 0x3089;
pub const EGL_GL_COLORSPACE_LINEAR: u32 = 0x308A;
pub const EGL_RENDER_BUFFER: u32 = 0x3086;
pub const EGL_BACK_BUFFER: u32 = 0x3084;
pub const EGL_SINGLE_BUFFER: u32 = 0x3085;
pub const EGL_SYNC_FENCE: u32 = 0x30F9;
pub const EGL_SYNC_CL_EVENT: u32 = 0x30FE;
pub const EGL_SYNC_NATIVE_FENCE_ANDROID: u32 = 0x3144;
pub const EGL_SYNC_FLUSH_COMMANDS_BIT: u32 = 0x0001;
pub const EGL_CONTEXT_MAJOR_VERSION_KHR: u32 = 0x3098;
pub const EGL_CONTEXT_MINOR_VERSION_KHR: u32 = 0x30FB;
pub const EGL_CONTEXT_FLAGS_KHR: u32 = 0x30FC;
pub const EGL_CONTEXT_OPENGL_DEBUG: u32 = 0x31B0;
pub const EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE: u32 = 0x31B1;
pub const EGL_CONTEXT_OPENGL_ROBUST_ACCESS: u32 = 0x31B2;
pub const EGL_CONTEXT_OPENGL_NO_ERROR_KHR: u32 = 0x31B3;
pub const EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY: u32 = 0x31BD;
pub const EGL_NO_RESET_NOTIFICATION: u32 = 0x31BE;
pub const EGL_LOSE_CONTEXT_ON_RESET: u32 = 0x31BF;
pub const EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR: u32 = 0x0001;
pub const EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE_BIT_KHR: u32 = 0x0002;
pub const EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR: u32 = 0x0004;

/// Computes `EGL_BUFFER_AGE_EXT` for the current back buffer slot.
///
/// Returns `0` when the slot has never been submitted or its dimensions no longer match the
/// surface; otherwise returns `frame_seq - last_submitted + 1`.
pub fn compute_buffer_age(frame_seq: u64, last_submitted: Option<u64>, size_matches: bool) -> i32 {
    if !size_matches {
        return 0;
    }
    let Some(last) = last_submitted else {
        return 0;
    };
    i32::try_from(frame_seq.saturating_sub(last).saturating_add(1)).unwrap_or(0)
}

/// Maps an EGL config's `(R, G, B, A)` channel sizes to its default GBM `EGL_NATIVE_VISUAL_ID`.
///
/// Defaults 8-bit configs to `ABGR8888`/`XBGR8888` so compositors picking configs by channel width
/// match Android `AHardwareBuffer` (`RGBA_8888`/`RGBX_8888`) byte order without R/B swap.
pub fn gbm_visual_id_for_rgba(r: i32, g: i32, b: i32, a: i32) -> Option<u32> {
    match (r, g, b, a) {
        (8, 8, 8, 8) => Some(DRM_FORMAT_ABGR8888),
        (8, 8, 8, 0) => Some(DRM_FORMAT_XBGR8888),
        (10, 10, 10, 2) => Some(DRM_FORMAT_ABGR2101010),
        (10, 10, 10, 0) => Some(DRM_FORMAT_XBGR2101010),
        (16, 16, 16, 16) => Some(DRM_FORMAT_ABGR16161616F),
        _ => None,
    }
}

/// Checks whether a GBM config with `(R, G, B, A)` sizes satisfies an explicit `EGL_NATIVE_VISUAL_ID`
/// filter, accepting both RGBA (`AB24`/`XB24`) and BGRA (`AR24`/`XR24`) 8-bit visuals.
pub fn gbm_visual_matches_rgba(visual: u32, r: i32, g: i32, b: i32, a: i32) -> bool {
    match visual {
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_ABGR8888 => (r, g, b, a) == (8, 8, 8, 8),
        DRM_FORMAT_XRGB8888 | DRM_FORMAT_XBGR8888 => (r, g, b, a) == (8, 8, 8, 0),
        DRM_FORMAT_ABGR2101010 => (r, g, b, a) == (10, 10, 10, 2),
        DRM_FORMAT_XBGR2101010 => (r, g, b, a) == (10, 10, 10, 0),
        DRM_FORMAT_ABGR16161616F => (r, g, b, a) == (16, 16, 16, 16),
        _ => false,
    }
}

/// Normalizes EGL 1.5 GLES context attributes for gfxstream's EGL 1.4 backend: folds boolean
/// debug/forward-compatible/robust attributes into `EGL_CONTEXT_FLAGS_KHR`, strips accepted
/// reset-notification strategies, and returns the index of `EGL_CONTEXT_MAJOR_VERSION_KHR == 2`
/// (with minor version absent or 0) so `CreateContext` can upgrade GLES 2.0 requests to GLES 3.0.
pub fn normalize_gles_context_attrs_pairs(
    pairs: &[(u32, i32)],
) -> Result<(Vec<i32>, Option<usize>), u32> {
    let mut out = Vec::with_capacity(pairs.len() * 2 + 3);
    let mut flags_idx: Option<usize> = None;
    let mut major_idx: Option<usize> = None;
    let mut minor_version: Option<i32> = None;
    let mut extra_flags: i32 = 0;

    for &(k, v) in pairs {
        match k {
            EGL_CONTEXT_MAJOR_VERSION_KHR => {
                major_idx = (v == 2).then_some(out.len() + 1);
                out.extend([k as i32, v]);
            }
            EGL_CONTEXT_MINOR_VERSION_KHR => {
                minor_version = Some(v);
                out.extend([k as i32, v]);
            }
            EGL_CONTEXT_FLAGS_KHR => {
                flags_idx = Some(out.len() + 1);
                out.extend([k as i32, v]);
            }
            EGL_CONTEXT_OPENGL_DEBUG => match v {
                0 => {}
                1 => extra_flags |= EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR as i32,
                _ => return Err(EGL_BAD_ATTRIBUTE),
            },
            EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE => match v {
                0 => {}
                1 => extra_flags |= EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE_BIT_KHR as i32,
                _ => return Err(EGL_BAD_ATTRIBUTE),
            },
            EGL_CONTEXT_OPENGL_ROBUST_ACCESS => match v {
                0 => {}
                1 => extra_flags |= EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR as i32,
                _ => return Err(EGL_BAD_ATTRIBUTE),
            },
            EGL_CONTEXT_OPENGL_NO_ERROR_KHR => match v {
                0 | 1 => out.extend([k as i32, v]),
                _ => return Err(EGL_BAD_ATTRIBUTE),
            },
            EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY
                if matches!(
                    v as u32,
                    EGL_NO_RESET_NOTIFICATION | EGL_LOSE_CONTEXT_ON_RESET
                ) => {}
            _ => out.extend([k as i32, v]),
        }
    }
    if minor_version.is_some_and(|m| m != 0) {
        major_idx = None;
    }
    if extra_flags != 0 {
        if let Some(idx) = flags_idx {
            out[idx] |= extra_flags;
        } else {
            out.extend([EGL_CONTEXT_FLAGS_KHR as i32, extra_flags]);
        }
    }
    out.push(EGL_NONE as i32);
    Ok((out, major_idx))
}

/// Validates and narrows window surface creation attributes per EGL 1.5 §3.5.1.
///
/// Accepts `EGL_GL_COLORSPACE_LINEAR` (stripping it before forwarding) and `EGL_RENDER_BUFFER`
/// (`EGL_BACK_BUFFER` or `EGL_SINGLE_BUFFER`), rejects unsupported `EGL_GL_COLORSPACE_SRGB` with
/// `EGL_BAD_MATCH`, and rejects any other attribute or invalid value with `EGL_BAD_ATTRIBUTE`.
pub fn filter_window_surface_attrs_pairs(pairs: &[(u32, i64)]) -> Result<Vec<i32>, u32> {
    let mut out = Vec::with_capacity(pairs.len() * 2 + 1);
    for &(k, v) in pairs {
        match k {
            EGL_GL_COLORSPACE => {
                if v == i64::from(EGL_GL_COLORSPACE_LINEAR) {
                    continue;
                }
                if v == i64::from(EGL_GL_COLORSPACE_SRGB) {
                    return Err(EGL_BAD_MATCH);
                }
                return Err(EGL_BAD_ATTRIBUTE);
            }
            EGL_RENDER_BUFFER => {
                if v != i64::from(EGL_BACK_BUFFER) && v != i64::from(EGL_SINGLE_BUFFER) {
                    return Err(EGL_BAD_ATTRIBUTE);
                }
                out.extend([k as i32, v as i32]);
            }
            _ => return Err(EGL_BAD_ATTRIBUTE),
        }
    }
    out.push(EGL_NONE as i32);
    Ok(out)
}

/// Validates and narrows surface creation attributes for gfxstream's EGL 1.4 backend.
///
/// Accepts `EGL_GL_COLORSPACE_LINEAR` (stripping it before forwarding), rejects unsupported
/// `EGL_GL_COLORSPACE_SRGB` with `EGL_BAD_MATCH`, rejects invalid colorspace values or out-of-range
/// attributes with `EGL_BAD_ATTRIBUTE`, and always terminates with `EGL_NONE`.
pub fn filter_surface_attrs_pairs(pairs: &[(u32, i64)]) -> Result<Vec<i32>, u32> {
    let mut out = Vec::with_capacity(pairs.len() * 2 + 1);
    for &(k, v) in pairs {
        if k == EGL_GL_COLORSPACE {
            if v == i64::from(EGL_GL_COLORSPACE_LINEAR) {
                continue;
            }
            if v == i64::from(EGL_GL_COLORSPACE_SRGB) {
                return Err(EGL_BAD_MATCH);
            }
            return Err(EGL_BAD_ATTRIBUTE);
        }
        let k32 = i32::try_from(k).map_err(|_| EGL_BAD_ATTRIBUTE)?;
        let v32 = i32::try_from(v).map_err(|_| EGL_BAD_ATTRIBUTE)?;
        out.extend([k32, v32]);
    }
    out.push(EGL_NONE as i32);
    Ok(out)
}

/// Validates EGL 1.5 `eglCreateSync` type/attributes and narrows attributes for `eglCreateSyncKHR`.
///
/// Returns `Ok(None)` for `EGL_SYNC_FENCE` (empty attribute list required by EGL 1.5 §3.8.1) and
/// `Ok(Some(int_attrs))` (`EGL_NONE`-terminated) for `EGL_SYNC_NATIVE_FENCE_ANDROID`.
pub fn prepare_create_sync_attrs(
    sync_type: u32,
    pairs: &[(u32, i64)],
) -> Result<Option<Vec<i32>>, u32> {
    match sync_type {
        EGL_SYNC_FENCE => {
            if !pairs.is_empty() {
                return Err(EGL_BAD_ATTRIBUTE);
            }
            Ok(None)
        }
        EGL_SYNC_NATIVE_FENCE_ANDROID => {
            let mut int_attrs = Vec::with_capacity(pairs.len() * 2 + 1);
            for &(k, v) in pairs {
                let k32 = i32::try_from(k).map_err(|_| EGL_BAD_ATTRIBUTE)?;
                let v32 = i32::try_from(v).map_err(|_| EGL_BAD_ATTRIBUTE)?;
                int_attrs.extend([k32, v32]);
            }
            int_attrs.push(EGL_NONE as i32);
            Ok(Some(int_attrs))
        }
        EGL_SYNC_CL_EVENT => Err(EGL_BAD_MATCH),
        _ => Err(EGL_BAD_ATTRIBUTE),
    }
}

/// Validates EGL 1.5 `eglClientWaitSync` flags, accepting only `0` or `EGL_SYNC_FLUSH_COMMANDS_BIT`.
pub fn validate_client_wait_sync_flags(flags: i32) -> Result<(), u32> {
    if (flags as u32) & !EGL_SYNC_FLUSH_COMMANDS_BIT != 0 {
        return Err(EGL_BAD_PARAMETER);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_age_tracks_double_and_triple_buffered_swaps() {
        // Fresh unsubmitted slot always reports age 0.
        assert_eq!(compute_buffer_age(0, None, true), 0);
        assert_eq!(compute_buffer_age(5, None, true), 0);

        // Resized slot invalidates history and reports age 0.
        assert_eq!(compute_buffer_age(5, Some(4), false), 0);

        // Immediate reuse of last submitted frame -> age 1.
        assert_eq!(compute_buffer_age(1, Some(1), true), 1);

        // Double-buffered alternating slots (slot 0 submitted at frame 1, slot 1 at frame 2).
        assert_eq!(compute_buffer_age(2, Some(1), true), 2);
        assert_eq!(compute_buffer_age(3, Some(2), true), 2);

        // Triple-buffered rotation (slot 0 submitted at frame 1, now at frame 3).
        assert_eq!(compute_buffer_age(3, Some(1), true), 3);

        // Out-of-range delta falls back safely to 0.
        assert_eq!(compute_buffer_age(u64::MAX, Some(0), true), 0);
    }

    #[test]
    fn gbm_visual_id_defaults_to_abgr_and_matches_both_byte_orders() {
        assert_eq!(
            gbm_visual_id_for_rgba(8, 8, 8, 8),
            Some(DRM_FORMAT_ABGR8888)
        );
        assert_eq!(
            gbm_visual_id_for_rgba(8, 8, 8, 0),
            Some(DRM_FORMAT_XBGR8888)
        );
        assert_eq!(
            gbm_visual_id_for_rgba(10, 10, 10, 2),
            Some(DRM_FORMAT_ABGR2101010)
        );
        assert_eq!(
            gbm_visual_id_for_rgba(10, 10, 10, 0),
            Some(DRM_FORMAT_XBGR2101010)
        );
        assert_eq!(
            gbm_visual_id_for_rgba(16, 16, 16, 16),
            Some(DRM_FORMAT_ABGR16161616F)
        );
        assert_eq!(gbm_visual_id_for_rgba(5, 6, 5, 0), None);

        assert!(gbm_visual_matches_rgba(DRM_FORMAT_ABGR8888, 8, 8, 8, 8));
        assert!(gbm_visual_matches_rgba(DRM_FORMAT_ARGB8888, 8, 8, 8, 8));
        assert!(!gbm_visual_matches_rgba(DRM_FORMAT_ABGR8888, 8, 8, 8, 0));

        assert!(gbm_visual_matches_rgba(DRM_FORMAT_XBGR8888, 8, 8, 8, 0));
        assert!(gbm_visual_matches_rgba(DRM_FORMAT_XRGB8888, 8, 8, 8, 0));
        assert!(!gbm_visual_matches_rgba(DRM_FORMAT_XBGR8888, 8, 8, 8, 8));
    }

    #[test]
    fn normalize_gles_attrs_accepts_reset_strategy_and_folds_flags() {
        let (attrs, major_idx) = normalize_gles_context_attrs_pairs(&[
            (EGL_CONTEXT_MAJOR_VERSION_KHR, 2),
            (EGL_CONTEXT_OPENGL_ROBUST_ACCESS, 1),
            (
                EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY,
                EGL_LOSE_CONTEXT_ON_RESET as i32,
            ),
            (EGL_CONTEXT_OPENGL_DEBUG, 1),
        ])
        .unwrap();
        assert_eq!(major_idx, Some(1));
        assert_eq!(
            attrs,
            vec![
                EGL_CONTEXT_MAJOR_VERSION_KHR as i32,
                2,
                EGL_CONTEXT_FLAGS_KHR as i32,
                (EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR | EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR)
                    as i32,
                EGL_NONE as i32,
            ]
        );

        // Non-zero minor version with major == 2 must not trigger a silent GLES 3.0 upgrade.
        let (_, minor_major) = normalize_gles_context_attrs_pairs(&[
            (EGL_CONTEXT_MAJOR_VERSION_KHR, 2),
            (EGL_CONTEXT_MINOR_VERSION_KHR, 1),
        ])
        .unwrap();
        assert_eq!(minor_major, None);

        // Invalid EGLBoolean context attributes must be rejected with EGL_BAD_ATTRIBUTE.
        assert_eq!(
            normalize_gles_context_attrs_pairs(&[(EGL_CONTEXT_OPENGL_DEBUG, 2)]),
            Err(EGL_BAD_ATTRIBUTE)
        );
        assert_eq!(
            normalize_gles_context_attrs_pairs(&[(EGL_CONTEXT_OPENGL_ROBUST_ACCESS, -1)]),
            Err(EGL_BAD_ATTRIBUTE)
        );

        // Unknown reset notification strategy must not be silently swallowed.
        let (bad_attrs, bad_major) = normalize_gles_context_attrs_pairs(&[
            (EGL_CONTEXT_MAJOR_VERSION_KHR, 3),
            (EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY, 0x1234),
        ])
        .unwrap();
        assert_eq!(bad_major, None);
        assert_eq!(
            bad_attrs,
            vec![
                EGL_CONTEXT_MAJOR_VERSION_KHR as i32,
                3,
                EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY as i32,
                0x1234,
                EGL_NONE as i32,
            ]
        );
    }

    #[test]
    fn normalize_gles_attrs_validates_no_error_and_mutual_exclusion() {
        // EGL_CONTEXT_OPENGL_NO_ERROR_KHR = 1 passes through unchanged.
        let (attrs, major_idx) = normalize_gles_context_attrs_pairs(&[
            (EGL_CONTEXT_MAJOR_VERSION_KHR, 3),
            (EGL_CONTEXT_MINOR_VERSION_KHR, 2),
            (EGL_CONTEXT_OPENGL_NO_ERROR_KHR, 1),
        ])
        .unwrap();
        assert_eq!(major_idx, None);
        assert_eq!(
            attrs,
            vec![
                EGL_CONTEXT_MAJOR_VERSION_KHR as i32,
                3,
                EGL_CONTEXT_MINOR_VERSION_KHR as i32,
                2,
                EGL_CONTEXT_OPENGL_NO_ERROR_KHR as i32,
                1,
                EGL_NONE as i32,
            ]
        );

        // NO_ERROR = 0 is compatible with DEBUG = 1.
        let (ok_attrs, _) = normalize_gles_context_attrs_pairs(&[
            (EGL_CONTEXT_OPENGL_NO_ERROR_KHR, 0),
            (EGL_CONTEXT_OPENGL_DEBUG, 1),
        ])
        .unwrap();
        assert_eq!(
            ok_attrs,
            vec![
                EGL_CONTEXT_OPENGL_NO_ERROR_KHR as i32,
                0,
                EGL_CONTEXT_FLAGS_KHR as i32,
                EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR as i32,
                EGL_NONE as i32,
            ]
        );

        // Invalid boolean values must be rejected with EGL_BAD_ATTRIBUTE.
        assert_eq!(
            normalize_gles_context_attrs_pairs(&[(EGL_CONTEXT_OPENGL_NO_ERROR_KHR, 2)]),
            Err(EGL_BAD_ATTRIBUTE)
        );
        assert_eq!(
            normalize_gles_context_attrs_pairs(&[(EGL_CONTEXT_OPENGL_NO_ERROR_KHR, -1)]),
            Err(EGL_BAD_ATTRIBUTE)
        );

        // DEBUG / ROBUST_ACCESS fold into EGL_CONTEXT_FLAGS_KHR while NO_ERROR passes through,
        // so the backend enforces `!supportsNoError -> EGL_BAD_ATTRIBUTE` before `EGL_BAD_MATCH`.
        let (folded, _) = normalize_gles_context_attrs_pairs(&[
            (EGL_CONTEXT_OPENGL_NO_ERROR_KHR, 1),
            (EGL_CONTEXT_OPENGL_DEBUG, 1),
            (EGL_CONTEXT_OPENGL_ROBUST_ACCESS, 1),
        ])
        .unwrap();
        assert_eq!(
            folded,
            vec![
                EGL_CONTEXT_OPENGL_NO_ERROR_KHR as i32,
                1,
                EGL_CONTEXT_FLAGS_KHR as i32,
                (EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR | EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR)
                    as i32,
                EGL_NONE as i32,
            ]
        );
    }

    #[test]
    fn filter_window_surface_attrs_enforces_whitelist() {
        assert_eq!(
            filter_window_surface_attrs_pairs(&[]),
            Ok(vec![EGL_NONE as i32])
        );
        assert_eq!(
            filter_window_surface_attrs_pairs(&[
                (EGL_GL_COLORSPACE, i64::from(EGL_GL_COLORSPACE_LINEAR)),
                (EGL_RENDER_BUFFER, i64::from(EGL_BACK_BUFFER)),
            ]),
            Ok(vec![
                EGL_RENDER_BUFFER as i32,
                EGL_BACK_BUFFER as i32,
                EGL_NONE as i32,
            ])
        );
        assert_eq!(
            filter_window_surface_attrs_pairs(&[(
                EGL_GL_COLORSPACE,
                i64::from(EGL_GL_COLORSPACE_SRGB)
            )]),
            Err(EGL_BAD_MATCH)
        );
        assert_eq!(
            filter_window_surface_attrs_pairs(&[(EGL_RENDER_BUFFER, 0x9999)]),
            Err(EGL_BAD_ATTRIBUTE)
        );
        assert_eq!(
            filter_window_surface_attrs_pairs(&[(0x3057, 64)]),
            Err(EGL_BAD_ATTRIBUTE)
        );
    }

    #[test]
    fn filter_surface_attrs_handles_colorspace_and_empty_lists() {
        assert_eq!(filter_surface_attrs_pairs(&[]), Ok(vec![EGL_NONE as i32]));
        assert_eq!(
            filter_surface_attrs_pairs(&[
                (0x3057, 64),
                (EGL_GL_COLORSPACE, i64::from(EGL_GL_COLORSPACE_LINEAR)),
                (0x3056, 32),
            ]),
            Ok(vec![0x3057, 64, 0x3056, 32, EGL_NONE as i32])
        );
        assert_eq!(
            filter_surface_attrs_pairs(&[(EGL_GL_COLORSPACE, i64::from(EGL_GL_COLORSPACE_SRGB))]),
            Err(EGL_BAD_MATCH)
        );
        assert_eq!(
            filter_surface_attrs_pairs(&[(EGL_GL_COLORSPACE, 0x9999)]),
            Err(EGL_BAD_ATTRIBUTE)
        );
        assert_eq!(
            filter_surface_attrs_pairs(&[(0x3057, i64::from(i32::MAX) + 1)]),
            Err(EGL_BAD_ATTRIBUTE)
        );
    }

    #[test]
    fn create_sync_attrs_and_wait_flags_enforce_egl15_rules() {
        assert_eq!(prepare_create_sync_attrs(EGL_SYNC_FENCE, &[]), Ok(None));
        assert_eq!(
            prepare_create_sync_attrs(EGL_SYNC_FENCE, &[(0x3145, 7)]),
            Err(EGL_BAD_ATTRIBUTE)
        );
        assert_eq!(
            prepare_create_sync_attrs(EGL_SYNC_NATIVE_FENCE_ANDROID, &[(0x3145, 7)]),
            Ok(Some(vec![0x3145, 7, EGL_NONE as i32]))
        );
        assert_eq!(
            prepare_create_sync_attrs(
                EGL_SYNC_NATIVE_FENCE_ANDROID,
                &[(0x3145, i64::from(i32::MAX) + 1)]
            ),
            Err(EGL_BAD_ATTRIBUTE)
        );
        assert_eq!(
            prepare_create_sync_attrs(EGL_SYNC_CL_EVENT, &[]),
            Err(EGL_BAD_MATCH)
        );
        assert_eq!(
            prepare_create_sync_attrs(0xdead_beef, &[]),
            Err(EGL_BAD_ATTRIBUTE)
        );

        assert_eq!(validate_client_wait_sync_flags(0), Ok(()));
        assert_eq!(
            validate_client_wait_sync_flags(EGL_SYNC_FLUSH_COMMANDS_BIT as i32),
            Ok(())
        );
        assert_eq!(validate_client_wait_sync_flags(0x2), Err(EGL_BAD_PARAMETER));
        assert_eq!(validate_client_wait_sync_flags(-1), Err(EGL_BAD_PARAMETER));
    }
}

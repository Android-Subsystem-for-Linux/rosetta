//! Pixel format conversion (`wl_shm::Format` <-> DRM fourcc), NEON-friendly 32bpp packing,
//! and OpenGL ES capability string helpers shared across host tests and Android runtime.

pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');

// Wayland `wl_shm::Format` enum discriminants: ARGB8888=0 and XRGB8888=1 differ from DRM fourcc.
pub const WL_SHM_FORMAT_ARGB8888: u32 = 0;
pub const WL_SHM_FORMAT_XRGB8888: u32 = 1;

pub const SUPPORTED_DMABUF_FORMATS: [u32; 4] = [
    DRM_FORMAT_ABGR8888,
    DRM_FORMAT_XBGR8888,
    DRM_FORMAT_ARGB8888,
    DRM_FORMAT_XRGB8888,
];

pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

/// Converts a Wayland `wl_shm::Format` wire value into its corresponding DRM fourcc.
pub fn wl_shm_format_to_drm(raw: u32) -> Option<u32> {
    match raw {
        WL_SHM_FORMAT_ARGB8888 => Some(DRM_FORMAT_ARGB8888),
        WL_SHM_FORMAT_XRGB8888 => Some(DRM_FORMAT_XRGB8888),
        DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => Some(raw),
        _ => None,
    }
}

pub fn is_bgra_fourcc(drm_fourcc: u32) -> bool {
    drm_fourcc == DRM_FORMAT_ARGB8888 || drm_fourcc == DRM_FORMAT_XRGB8888
}

pub fn is_opaque_fourcc(drm_fourcc: u32) -> bool {
    drm_fourcc == DRM_FORMAT_XRGB8888 || drm_fourcc == DRM_FORMAT_XBGR8888
}

pub fn is_supported_fourcc(drm_fourcc: u32) -> bool {
    matches!(
        drm_fourcc,
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888
    )
}

/// Maps a DRM fourcc to `(upload_fourcc, swizzle_rb)` accepted by gfxstream's GLES backend.
/// When `bgra_supported` is false (Android GLES), BGRA formats swizzle to RGBA8 byte order.
pub fn upload_fourcc(drm_fourcc: u32, bgra_supported: bool) -> Option<(u32, bool)> {
    if !is_supported_fourcc(drm_fourcc) {
        return None;
    }
    if is_bgra_fourcc(drm_fourcc) && !bgra_supported {
        let target = if drm_fourcc == DRM_FORMAT_XRGB8888 {
            DRM_FORMAT_XBGR8888
        } else {
            DRM_FORMAT_ABGR8888
        };
        Some((target, true))
    } else {
        Some((drm_fourcc, false))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Packs a strided 32bpp sub-rectangle into tightly packed rows, optionally swizzling BGRA -> RGBA
/// and forcing opaque alpha (`0xFF`) for XRGB/XBGR surfaces.
pub fn pack_rect_32bpp(
    src: &[u8],
    src_stride: usize,
    rect: PixelRect,
    swizzle_rb: bool,
    force_opaque: bool,
    dst: &mut Vec<u8>,
) -> Result<(), &'static str> {
    let row_bytes = rect.width.checked_mul(4).ok_or("row byte overflow")?;
    let x_bytes = rect.x.checked_mul(4).ok_or("x offset overflow")?;
    if x_bytes
        .checked_add(row_bytes)
        .is_none_or(|end| end > src_stride)
    {
        return Err("sub-rect exceeds stride");
    }
    let last_row = rect.y.checked_add(rect.height).ok_or("y height overflow")?;
    let required = last_row
        .checked_mul(src_stride)
        .ok_or("buffer size overflow")?;
    if required > src.len() {
        return Err("sub-rect exceeds shared buffer size");
    }

    let total_bytes = row_bytes
        .checked_mul(rect.height)
        .ok_or("packed size overflow")?;
    dst.resize(total_bytes, 0);

    match (swizzle_rb, force_opaque) {
        (true, true) => {
            for (row_idx, row) in (rect.y..last_row).enumerate() {
                let start = row * src_stride + x_bytes;
                let s_line = &src[start..start + row_bytes];
                let d_line = &mut dst[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                for (s, d) in s_line
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(d_line.as_chunks_mut::<4>().0.iter_mut())
                {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 0xff;
                }
            }
        }
        (true, false) => {
            for (row_idx, row) in (rect.y..last_row).enumerate() {
                let start = row * src_stride + x_bytes;
                let s_line = &src[start..start + row_bytes];
                let d_line = &mut dst[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                for (s, d) in s_line
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(d_line.as_chunks_mut::<4>().0.iter_mut())
                {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = s[3];
                }
            }
        }
        (false, true) => {
            for (row_idx, row) in (rect.y..last_row).enumerate() {
                let start = row * src_stride + x_bytes;
                let s_line = &src[start..start + row_bytes];
                let d_line = &mut dst[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                for (s, d) in s_line
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(d_line.as_chunks_mut::<4>().0.iter_mut())
                {
                    d[0] = s[0];
                    d[1] = s[1];
                    d[2] = s[2];
                    d[3] = 0xff;
                }
            }
        }
        (false, false) => {
            for (row_idx, row) in (rect.y..last_row).enumerate() {
                let start = row * src_stride + x_bytes;
                let s_line = &src[start..start + row_bytes];
                let d_line = &mut dst[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                d_line.copy_from_slice(s_line);
            }
        }
    }
    Ok(())
}

/// Parses an OpenGL ES version string such as "OpenGL ES 3.2 V@0530.0" into (major, minor).
pub fn parse_gles_version(version: &str) -> Option<(u32, u32)> {
    let rest = version.strip_prefix("OpenGL ES ")?;
    let token = rest.split_whitespace().next()?;
    let (maj, min) = token.split_once('.')?;
    let major = maj.parse::<u32>().ok()?;
    let minor_digits: String = min.chars().take_while(|c| c.is_ascii_digit()).collect();
    let minor = minor_digits.parse::<u32>().ok()?;
    Some((major, minor))
}

/// Returns true if a GL renderer string belongs to a known software rasterizer.
pub fn is_software_renderer(renderer: &str) -> bool {
    let lower = renderer.to_ascii_lowercase();
    lower.contains("swiftshader")
        || lower.contains("llvmpipe")
        || lower.contains("softpipe")
        || lower.contains("lavapipe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wl_shm_format_maps_core_enums_and_fourccs() {
        assert_eq!(wl_shm_format_to_drm(0), Some(DRM_FORMAT_ARGB8888));
        assert_eq!(wl_shm_format_to_drm(1), Some(DRM_FORMAT_XRGB8888));
        assert_eq!(
            wl_shm_format_to_drm(DRM_FORMAT_ABGR8888),
            Some(DRM_FORMAT_ABGR8888)
        );
        assert_eq!(
            wl_shm_format_to_drm(DRM_FORMAT_XBGR8888),
            Some(DRM_FORMAT_XBGR8888)
        );
        assert_eq!(wl_shm_format_to_drm(0xdead_beef), None);
    }

    #[test]
    fn pack_rect_swizzles_bgra_to_rgba_and_forces_opaque() {
        let src = [
            10, 20, 30, 40, 50, 60, 70, 80, // row 0
            1, 2, 3, 4, 5, 6, 7, 8, // row 1
        ];
        let mut out = Vec::new();
        let rect = PixelRect {
            x: 1,
            y: 0,
            width: 1,
            height: 2,
        };
        pack_rect_32bpp(&src, 8, rect, true, false, &mut out).expect("swizzle");
        assert_eq!(out, [70, 60, 50, 80, 7, 6, 5, 8]);

        pack_rect_32bpp(&src, 8, rect, true, true, &mut out).expect("swizzle+opaque");
        assert_eq!(out, [70, 60, 50, 0xff, 7, 6, 5, 0xff]);

        assert!(
            pack_rect_32bpp(
                &src,
                8,
                PixelRect {
                    x: 2,
                    y: 0,
                    width: 1,
                    height: 1,
                },
                false,
                false,
                &mut out,
            )
            .is_err()
        );
    }

    #[test]
    fn parse_gles_version_and_software_renderer_checks() {
        assert_eq!(parse_gles_version("OpenGL ES 3.2 V@0615.0"), Some((3, 2)));
        assert_eq!(parse_gles_version("4.6.0 NVIDIA"), None);
        assert!(is_software_renderer("Google SwiftShader"));
        assert!(!is_software_renderer("Adreno (TM) 619"));
    }
}

//! Generated Protobuf messages for the host-guest display control protocol and pixel helpers.

pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/rosetta.display.rs"));
}

pub const PROTOCOL_VERSION: u32 = 1;

// DRM fourcc codes shared with Wayland wl_shm and gfxstream GfxstreamFormat.
pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');

pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub fn is_bgra_fourcc(drm_fourcc: u32) -> bool {
    drm_fourcc == DRM_FORMAT_ARGB8888 || drm_fourcc == DRM_FORMAT_XRGB8888
}

pub fn is_opaque_fourcc(drm_fourcc: u32) -> bool {
    drm_fourcc == DRM_FORMAT_XRGB8888 || drm_fourcc == DRM_FORMAT_XBGR8888
}

pub fn is_supported_shm_fourcc(drm_fourcc: u32) -> bool {
    matches!(
        drm_fourcc,
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888
    )
}

/// Maps a Wayland/DRM fourcc to the upload format accepted by the host gfxstream backend.
/// When the host GLES driver lacks BGRA8 upload support, BGRA formats are swizzled to ABGR8888
/// (RGBA byte order) during packing.
pub fn upload_fourcc(drm_fourcc: u32, bgra_supported: bool) -> Option<(u32, bool)> {
    if !is_supported_shm_fourcc(drm_fourcc) {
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

#[derive(Clone, Copy, Debug)]
pub struct PixelRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Packs a strided 32bpp sub-rectangle into tightly packed rows, optionally swizzling BGRA -> RGBA
/// and forcing opaque alpha (`0xFF`) for XRGB/XBGR surfaces whose unused byte is undefined.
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
    dst.clear();
    dst.reserve(total_bytes);

    for row in rect.y..last_row {
        let start = row * src_stride + x_bytes;
        let line = &src[start..start + row_bytes];
        if swizzle_rb {
            for px in line.as_chunks::<4>().0 {
                let a = if force_opaque { 0xff } else { px[3] };
                dst.extend_from_slice(&[px[2], px[1], px[0], a]);
            }
        } else if force_opaque {
            for px in line.as_chunks::<4>().0 {
                dst.extend_from_slice(&[px[0], px[1], px[2], 0xff]);
            }
        } else {
            dst.extend_from_slice(line);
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
    use prost::Message;

    #[test]
    fn pack_rect_swizzles_bgra_to_rgba_and_checks_bounds() {
        // 2x2 BGRA image (stride 8)
        let src = [
            10, 20, 30, 40, 50, 60, 70, 80, // row 0
            1, 2, 3, 4, 5, 6, 7, 8, // row 1
        ];
        let mut out = Vec::new();
        pack_rect_32bpp(
            &src,
            8,
            PixelRect {
                x: 1,
                y: 0,
                width: 1,
                height: 2,
            },
            true,
            false,
            &mut out,
        )
        .expect("valid sub-rect");
        assert_eq!(out, [70, 60, 50, 80, 7, 6, 5, 8]);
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
        assert!(
            pack_rect_32bpp(
                &src,
                8,
                PixelRect {
                    x: 0,
                    y: 1,
                    width: 1,
                    height: 2,
                },
                false,
                false,
                &mut out,
            )
            .is_err()
        );
    }

    #[test]
    fn parse_gles_version_handles_adreno_and_mali_strings() {
        assert_eq!(parse_gles_version("OpenGL ES 3.2 V@0615.0"), Some((3, 2)));
        assert_eq!(parse_gles_version("OpenGL ES 3.1 v1.r32p1"), Some((3, 1)));
        assert_eq!(parse_gles_version("OpenGL ES 2.0"), Some((2, 0)));
        assert_eq!(parse_gles_version("4.6.0 NVIDIA"), None);
    }

    #[test]
    fn software_renderer_detection_rejects_swiftshader_and_accepts_hardware() {
        assert!(is_software_renderer("Google SwiftShader"));
        assert!(is_software_renderer("llvmpipe (LLVM 18.1.3)"));
        assert!(!is_software_renderer("Adreno (TM) 619"));
        assert!(!is_software_renderer("Mali-G710"));
    }

    #[test]
    fn protobuf_roundtrip_preserves_present_scene() {
        let msg = pb::GuestMessage {
            payload: Some(pb::guest_message::Payload::Present(pb::PresentScene {
                frame_seq: 42,
                layers: vec![pb::ComposeLayer {
                    cb_handle: 7,
                    compose_mode: pb::ComposeMode::Device as i32,
                    dst_left: 0,
                    dst_top: 0,
                    dst_right: 1920,
                    dst_bottom: 1080,
                    src_left: 0.0,
                    src_top: 0.0,
                    src_right: 1920.0,
                    src_bottom: 1080.0,
                    blend_mode: pb::BlendMode::None as i32,
                    alpha: 1.0,
                    color_rgba: 0,
                    transform: 0,
                    direct_scanout: true,
                }],
            })),
        };
        let encoded = msg.encode_to_vec();
        let decoded = pb::GuestMessage::decode(encoded.as_slice()).expect("decode");
        assert_eq!(decoded, msg);
    }
}

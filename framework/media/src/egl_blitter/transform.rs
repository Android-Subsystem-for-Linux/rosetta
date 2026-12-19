//! Pure-Rust 2D UV transform matrices, aspect-preserving center-crop math, and BT.601/BT.709
//! YUV-to-RGB color matrices shared by `EglBlitter` and verified by host unit tests.

/// Clockwise rotation applied when sampling the source texture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlitRotation {
    #[default]
    Rotate0,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl BlitRotation {
    /// Converts clockwise degrees (`0`, `90`, `180`, `270`) into [`BlitRotation`].
    pub fn from_degrees(degrees: u32) -> Result<Self, String> {
        match degrees {
            0 => Ok(Self::Rotate0),
            90 => Ok(Self::Rotate90),
            180 => Ok(Self::Rotate180),
            270 => Ok(Self::Rotate270),
            other => Err(format!(
                "unsupported blit rotation degrees {other} (expected 0/90/180/270)"
            )),
        }
    }
}

/// 2D texture sampling transform for single-pass GLES3 blitting:
/// `Source -> Rotate(CW) -> Crop(normalized post-rotation rect) -> MirrorH -> FlipY -> Output`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlitTransform {
    pub rotation: BlitRotation,
    pub mirror_horizontal: bool,
    pub flip_y: bool,
    /// Normalized `[u_min, v_min, u_max, v_max]` crop rectangle in post-rotation space (`[0, 1]`).
    pub crop_norm: [f32; 4],
}

impl Default for BlitTransform {
    fn default() -> Self {
        Self {
            rotation: BlitRotation::Rotate0,
            mirror_horizontal: false,
            flip_y: false,
            crop_norm: [0.0, 0.0, 1.0, 1.0],
        }
    }
}

impl BlitTransform {
    /// Sets `crop_norm` to preserve the aspect ratio of `(dst_w, dst_h)` by center-cropping
    /// a post-rotation source of size `(rot_src_w, rot_src_h)`.
    pub fn with_aspect_center_crop(
        mut self,
        rot_src_w: u32,
        rot_src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Self {
        self.crop_norm = compute_aspect_crop_norm(rot_src_w, rot_src_h, dst_w, dst_h);
        self
    }

    /// Sets `crop_norm` from pixel coordinates `[left, top, right, bottom]` in a `buf_w x buf_h`
    /// source buffer (assuming `Rotate0`; for rotated buffers, crop applies post-rotation).
    pub fn with_pixel_crop(mut self, crop: [i32; 4], buf_w: u32, buf_h: u32) -> Self {
        if buf_w > 0 && buf_h > 0 && crop[2] > crop[0] && crop[3] > crop[1] {
            let bw = buf_w as f32;
            let bh = buf_h as f32;
            self.crop_norm = [
                (crop[0] as f32 / bw).clamp(0.0, 1.0),
                (crop[1] as f32 / bh).clamp(0.0, 1.0),
                (crop[2] as f32 / bw).clamp(0.0, 1.0),
                (crop[3] as f32 / bh).clamp(0.0, 1.0),
            ];
        }
        self
    }
}

/// Computes normalized `[u0, v0, u1, v1]` center-crop bounds in `[0.0, 1.0]` so a source of
/// `(src_w, src_h)` matches `(dst_w, dst_h)` without stretching.
pub fn compute_aspect_crop_norm(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> [f32; 4] {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let src_ar = (src_w as f64) / (src_h as f64);
    let dst_ar = (dst_w as f64) / (dst_h as f64);
    if (src_ar - dst_ar).abs() < 1e-6 {
        [0.0, 0.0, 1.0, 1.0]
    } else if src_ar > dst_ar {
        let keep = (dst_ar / src_ar) as f32;
        let margin = (1.0 - keep) * 0.5;
        [margin, 0.0, 1.0 - margin, 1.0]
    } else {
        let keep = (src_ar / dst_ar) as f32;
        let margin = (1.0 - keep) * 0.5;
        [0.0, margin, 1.0, 1.0 - margin]
    }
}

/// 2D affine matrix `[[a, b, tx], [c, d, ty]]` mapping `(x, y) -> (a*x + b*y + tx, c*x + d*y + ty)`.
#[derive(Clone, Copy)]
struct Affine2d {
    a: f32,
    b: f32,
    tx: f32,
    c: f32,
    d: f32,
    ty: f32,
}

impl Affine2d {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        tx: 0.0,
        c: 0.0,
        d: 1.0,
        ty: 0.0,
    };

    const fn new(a: f32, b: f32, tx: f32, c: f32, d: f32, ty: f32) -> Self {
        Self { a, b, tx, c, d, ty }
    }

    fn mul(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.b * rhs.c,
            b: self.a * rhs.b + self.b * rhs.d,
            tx: self.a * rhs.tx + self.b * rhs.ty + self.tx,
            c: self.c * rhs.a + self.d * rhs.c,
            d: self.c * rhs.b + self.d * rhs.d,
            ty: self.c * rhs.tx + self.d * rhs.ty + self.ty,
        }
    }

    /// Converts to OpenGL column-major 4x4 matrix `[col0, col1, col2, col3]`.
    fn to_gl_mat4(self) -> [f32; 16] {
        [
            self.a, self.c, 0.0, 0.0, // col 0 (x)
            self.b, self.d, 0.0, 0.0, // col 1 (y)
            0.0, 0.0, 1.0, 0.0, // col 2 (z)
            self.tx, self.ty, 0.0, 1.0, // col 3 (translation)
        ]
    }
}

/// Builds an OpenGL column-major 4x4 texture transform matrix mapping output UV `q = (qx, qy)`
/// (top-left `(0, 0)` to bottom-right `(1, 1)`) to source texture UV `(u, v)`.
pub fn build_uv_matrix(transform: BlitTransform) -> [f32; 16] {
    let m_flip = if transform.flip_y {
        Affine2d::new(1.0, 0.0, 0.0, 0.0, -1.0, 1.0)
    } else {
        Affine2d::IDENTITY
    };
    let m_mirror = if transform.mirror_horizontal {
        Affine2d::new(-1.0, 0.0, 1.0, 0.0, 1.0, 0.0)
    } else {
        Affine2d::IDENTITY
    };
    let [u0, v0, u1, v1] = transform.crop_norm;
    let m_crop = Affine2d::new(u1 - u0, 0.0, u0, 0.0, v1 - v0, v0);
    let m_inv_rot = match transform.rotation {
        BlitRotation::Rotate0 => Affine2d::IDENTITY,
        // 90° CW: u = ry, v = 1 - rx
        BlitRotation::Rotate90 => Affine2d::new(0.0, 1.0, 0.0, -1.0, 0.0, 1.0),
        // 180°: u = 1 - rx, v = 1 - ry
        BlitRotation::Rotate180 => Affine2d::new(-1.0, 0.0, 1.0, 0.0, -1.0, 1.0),
        // 270° CW (90° CCW): u = 1 - ry, v = rx
        BlitRotation::Rotate270 => Affine2d::new(0.0, -1.0, 1.0, 1.0, 0.0, 0.0),
    };
    m_inv_rot.mul(m_crop).mul(m_mirror).mul(m_flip).to_gl_mat4()
}

/// YUV -> RGB color matrix standard and range for CPU NV12 upload blits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorMatrix {
    #[default]
    Bt601Limited,
    Bt601Full,
    Bt709Limited,
    Bt709Full,
}

impl ColorMatrix {
    /// Returns `(yuv_offset, col_major_4x4_matrix)` such that
    /// `rgb = (matrix * vec4(yuv - offset.xyz, 1.0)).rgb`.
    pub fn shader_uniforms(self) -> ([f32; 4], [f32; 16]) {
        const CHROMA_BIAS: f32 = 128.0 / 255.0;
        const LIMITED_Y_BIAS: f32 = 16.0 / 255.0;
        const LIMITED_Y_SCALE: f32 = 255.0 / 219.0;

        match self {
            Self::Bt601Limited => (
                [LIMITED_Y_BIAS, CHROMA_BIAS, CHROMA_BIAS, 0.0],
                col_major_3x3(
                    [LIMITED_Y_SCALE, 0.0, 1.596_026_8],
                    [LIMITED_Y_SCALE, -0.391_762_3, -0.812_967_66],
                    [LIMITED_Y_SCALE, 2.017_232_2, 0.0],
                ),
            ),
            Self::Bt601Full => (
                [0.0, CHROMA_BIAS, CHROMA_BIAS, 0.0],
                col_major_3x3(
                    [1.0, 0.0, 1.402],
                    [1.0, -0.344_136, -0.714_136],
                    [1.0, 1.772, 0.0],
                ),
            ),
            Self::Bt709Limited => (
                [LIMITED_Y_BIAS, CHROMA_BIAS, CHROMA_BIAS, 0.0],
                col_major_3x3(
                    [LIMITED_Y_SCALE, 0.0, 1.792_741_1],
                    [LIMITED_Y_SCALE, -0.213_248_61, -0.532_909_33],
                    [LIMITED_Y_SCALE, 2.112_401_7, 0.0],
                ),
            ),
            Self::Bt709Full => (
                [0.0, CHROMA_BIAS, CHROMA_BIAS, 0.0],
                col_major_3x3(
                    [1.0, 0.0, 1.5748],
                    [1.0, -0.187_324, -0.468_124],
                    [1.0, 1.8556, 0.0],
                ),
            ),
        }
    }
}

fn col_major_3x3(r: [f32; 3], g: [f32; 3], b: [f32; 3]) -> [f32; 16] {
    [
        r[0], g[0], b[0], 0.0, // col 0 (Y)
        r[1], g[1], b[1], 0.0, // col 1 (U)
        r[2], g[2], b[2], 0.0, // col 2 (V)
        0.0, 0.0, 0.0, 1.0, // col 3
    ]
}

/// 32bpp CPU pixel format for Path B (`GL_RGBA` upload + single-pass channel swizzle).
///
/// Byte order follows Linux V4L2 (`V4L2_PIX_FMT_*`) / `contracts/dbus/src/codec.rs` conventions:
/// - `Abgr32` (`V4L2_PIX_FMT_ABGR32` / `DRM_FORMAT_ARGB8888`): `[B, G, R, A]`
/// - `Xbgr32` (`V4L2_PIX_FMT_XBGR32` / `DRM_FORMAT_XRGB8888`): `[B, G, R, X]`
/// - `Argb32` (`V4L2_PIX_FMT_ARGB32` / `DRM_FORMAT_BGRA8888`): `[A, R, G, B]`
/// - `Xrgb32` (`V4L2_PIX_FMT_XRGB32` / `DRM_FORMAT_BGRX8888`): `[X, R, G, B]`
/// - `Rgba32` (`V4L2_PIX_FMT_RGBA32` / `DRM_FORMAT_ABGR8888`): `[R, G, B, A]`
/// - `Rgbx32` (`V4L2_PIX_FMT_RGBX32` / `DRM_FORMAT_XBGR8888`): `[R, G, B, X]`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum CpuRgbaFormat {
    Rgba32 = 0,
    Rgbx32 = 1,
    Abgr32 = 2,
    Xbgr32 = 3,
    Argb32 = 4,
    Xrgb32 = 5,
}

#[cfg(test)]
mod tests {
    use super::{
        BlitRotation, BlitTransform, ColorMatrix, build_uv_matrix, compute_aspect_crop_norm,
    };

    fn apply_mat4(m: &[f32; 16], x: f32, y: f32) -> (f32, f32) {
        let u = m[0] * x + m[4] * y + m[12];
        let v = m[1] * x + m[5] * y + m[13];
        (u, v)
    }

    fn assert_approx(got: (f32, f32), exp: (f32, f32)) {
        assert!(
            (got.0 - exp.0).abs() < 1e-5 && (got.1 - exp.1).abs() < 1e-5,
            "got {got:?}, expected {exp:?}"
        );
    }

    #[test]
    fn uv_matrix_matches_0_90_180_270_rotations() {
        // Rotate0: identity
        let m0 = build_uv_matrix(BlitTransform::default());
        assert_approx(apply_mat4(&m0, 0.0, 0.0), (0.0, 0.0));
        assert_approx(apply_mat4(&m0, 1.0, 0.0), (1.0, 0.0));
        assert_approx(apply_mat4(&m0, 0.0, 1.0), (0.0, 1.0));

        // Rotate90 CW: output top-left samples source bottom-left (0, 1); output top-right samples (0, 0)
        let m90 = build_uv_matrix(BlitTransform {
            rotation: BlitRotation::Rotate90,
            ..Default::default()
        });
        assert_approx(apply_mat4(&m90, 0.0, 0.0), (0.0, 1.0));
        assert_approx(apply_mat4(&m90, 1.0, 0.0), (0.0, 0.0));
        assert_approx(apply_mat4(&m90, 0.0, 1.0), (1.0, 1.0));

        // Rotate180: output top-left samples source bottom-right (1, 1)
        let m180 = build_uv_matrix(BlitTransform {
            rotation: BlitRotation::Rotate180,
            ..Default::default()
        });
        assert_approx(apply_mat4(&m180, 0.0, 0.0), (1.0, 1.0));
        assert_approx(apply_mat4(&m180, 1.0, 1.0), (0.0, 0.0));

        // Rotate270 CW: output top-left samples source top-right (1, 0); output bottom-left samples (0, 0)
        let m270 = build_uv_matrix(BlitTransform {
            rotation: BlitRotation::Rotate270,
            ..Default::default()
        });
        assert_approx(apply_mat4(&m270, 0.0, 0.0), (1.0, 0.0));
        assert_approx(apply_mat4(&m270, 0.0, 1.0), (0.0, 0.0));
        assert_approx(apply_mat4(&m270, 1.0, 0.0), (1.0, 1.0));
    }

    #[test]
    fn uv_matrix_combines_mirror_flip_y_and_aspect_crop() {
        let crop = compute_aspect_crop_norm(16, 8, 4, 4);
        assert!((crop[0] - 0.25).abs() < 1e-5);
        assert!((crop[2] - 0.75).abs() < 1e-5);

        let m = build_uv_matrix(BlitTransform {
            rotation: BlitRotation::Rotate0,
            mirror_horizontal: true,
            flip_y: true,
            crop_norm: crop,
        });
        // Output top-left (0,0) -> flip_y (0,1) -> mirror (1,1) -> crop (0.75, 1.0)
        assert_approx(apply_mat4(&m, 0.0, 0.0), (0.75, 1.0));
        // Output bottom-right (1,1) -> flip_y (1,0) -> mirror (0,0) -> crop (0.25, 0.0)
        assert_approx(apply_mat4(&m, 1.0, 1.0), (0.25, 0.0));
    }

    #[test]
    fn color_matrices_convert_neutral_gray_and_black_white() {
        for mat in [
            ColorMatrix::Bt601Limited,
            ColorMatrix::Bt601Full,
            ColorMatrix::Bt709Limited,
            ColorMatrix::Bt709Full,
        ] {
            let (off, m) = mat.shader_uniforms();
            let (y_black, y_white) = match mat {
                ColorMatrix::Bt601Limited | ColorMatrix::Bt709Limited => {
                    (16.0 / 255.0, 235.0 / 255.0)
                }
                ColorMatrix::Bt601Full | ColorMatrix::Bt709Full => (0.0, 1.0),
            };
            let eval = |y: f32, u: f32, v: f32| -> [f32; 3] {
                let dy = y - off[0];
                let du = u - off[1];
                let dv = v - off[2];
                [
                    m[0] * dy + m[4] * du + m[8] * dv,
                    m[1] * dy + m[5] * du + m[9] * dv,
                    m[2] * dy + m[6] * du + m[10] * dv,
                ]
            };
            let black = eval(y_black, 128.0 / 255.0, 128.0 / 255.0);
            let white = eval(y_white, 128.0 / 255.0, 128.0 / 255.0);
            for c in black {
                assert!(c.abs() < 1e-4, "{mat:?} black={black:?}");
            }
            for c in white {
                assert!((c - 1.0).abs() < 1e-4, "{mat:?} white={white:?}");
            }
        }
    }
}

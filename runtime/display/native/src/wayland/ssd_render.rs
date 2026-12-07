//! Pure-Rust SSD titlebar rasterizer powered by `tiny-skia 0.11` (vector chrome & window buttons)
//! and `fontdue 0.9` (lazy-loaded HarmonyOS Sans glyphs with built-in 5x7 ASCII fallback for tests).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use fontdue::{Font, FontSettings};
use log::warn;
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

use super::wm::SSD_TITLEBAR_HEIGHT;

pub const BUTTON_WIDTH_DP: i32 = 34;
pub const BUTTON_COUNT: i32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SsdButton {
    #[default]
    None,
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Debug)]
pub enum TitlebarFontSource {
    FileSlice {
        path: PathBuf,
        offset: u64,
        length: u64,
    },
    Bytes(Vec<u8>),
}

#[derive(Clone, Debug, Default)]
pub struct TitlebarFontConfig {
    pub primary: Option<TitlebarFontSource>,
    pub fallback: Option<TitlebarFontSource>,
}

/// Lazily loads primary (Latin) and fallback (CJK) fonts only when an SSD titlebar renders.
#[derive(Default)]
pub struct SsdFontBank {
    config: TitlebarFontConfig,
    primary_loaded: bool,
    primary: Option<Font>,
    fallback_loaded: bool,
    fallback: Option<Font>,
}

impl SsdFontBank {
    pub fn new(config: TitlebarFontConfig) -> Self {
        Self {
            config,
            primary_loaded: false,
            primary: None,
            fallback_loaded: false,
            fallback: None,
        }
    }

    fn ensure_primary(&mut self) -> Option<&Font> {
        if !self.primary_loaded {
            self.primary_loaded = true;
            self.primary = self.config.primary.as_ref().and_then(load_font_source);
        }
        self.primary.as_ref()
    }

    fn ensure_fallback(&mut self) -> Option<&Font> {
        if !self.fallback_loaded {
            self.fallback_loaded = true;
            self.fallback = self.config.fallback.as_ref().and_then(load_font_source);
        }
        self.fallback.as_ref()
    }

    fn rasterize_char(&mut self, ch: char, px_size: f32) -> Option<(fontdue::Metrics, Vec<u8>)> {
        let has_primary_glyph = self
            .ensure_primary()
            .is_some_and(|f| f.lookup_glyph_index(ch) != 0);
        if has_primary_glyph {
            return self.primary.as_ref().map(|f| f.rasterize(ch, px_size));
        }
        let has_fallback_glyph = self
            .ensure_fallback()
            .is_some_and(|f| f.lookup_glyph_index(ch) != 0);
        if has_fallback_glyph {
            return self.fallback.as_ref().map(|f| f.rasterize(ch, px_size));
        }
        self.primary
            .as_ref()
            .or(self.fallback.as_ref())
            .map(|f| f.rasterize(ch, px_size))
    }

    fn has_any_font(&mut self) -> bool {
        self.ensure_primary().is_some() || self.ensure_fallback().is_some()
    }
}

fn load_font_source(src: &TitlebarFontSource) -> Option<Font> {
    let bytes = match src {
        TitlebarFontSource::Bytes(b) => b.clone(),
        TitlebarFontSource::FileSlice {
            path,
            offset,
            length,
        } => {
            if *length == 0 || *length > 32 * 1024 * 1024 {
                return None;
            }
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(err) => {
                    warn!("SSD font open {} failed: {err}", path.display());
                    return None;
                }
            };
            if let Err(err) = file.seek(SeekFrom::Start(*offset)) {
                warn!("SSD font seek {} failed: {err}", path.display());
                return None;
            }
            let mut buf = vec![0u8; *length as usize];
            if let Err(err) = file.read_exact(&mut buf) {
                warn!("SSD font read {} failed: {err}", path.display());
                return None;
            }
            buf
        }
    };
    let settings = FontSettings {
        scale: 40.0,
        load_substitutions: false,
        ..FontSettings::default()
    };
    match Font::from_bytes(bytes, settings) {
        Ok(font) => Some(font),
        Err(err) => {
            warn!("SSD font parse failed: {err}");
            None
        }
    }
}

/// Parameters for rasterizing a single SSD titlebar into premultiplied RGBA8 (`ABGR8888`).
pub struct TitlebarRenderParams<'a> {
    pub phys_w: u32,
    pub phys_h: u32,
    pub scale: f32,
    pub title: &'a str,
    pub active: bool,
    pub maximized: bool,
    pub floating: bool,
    pub hover: SsdButton,
}

/// Renders the SSD titlebar into premultiplied RGBA8 pixels matching `DRM_FORMAT_ABGR8888`.
pub fn render_titlebar_rgba8(
    fonts: &mut SsdFontBank,
    params: &TitlebarRenderParams<'_>,
) -> Option<Vec<u8>> {
    let mut pixmap = Pixmap::new(params.phys_w.max(1), params.phys_h.max(1))?;
    let w = params.phys_w as f32;
    let h = params.phys_h as f32;
    let s = params.scale.max(0.5);

    // Background fill with rounded top corners when floating (fully opaque square when maximized/tiled).
    let bg_alpha = if params.floating { 0xF5 } else { 0xFF };
    let bg_color = if params.active {
        Color::from_rgba8(0x24, 0x1B, 0x2B, bg_alpha)
    } else {
        Color::from_rgba8(0x1B, 0x14, 0x21, bg_alpha)
    };
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(bg_color);
    let radius = if params.floating {
        (8.0 * s).min(h * 0.45)
    } else {
        0.0
    };
    if let Some(bg_path) = top_rounded_rect_path(w, h, radius) {
        pixmap.fill_path(
            &bg_path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // Bottom 1px hairline separator.
    paint.set_color(if params.active {
        Color::from_rgba8(0x4A, 0x35, 0x59, 0xFF)
    } else {
        Color::from_rgba8(0x30, 0x23, 0x3A, 0xFF)
    });
    if let Some(line_rect) = Rect::from_xywh(0.0, (h - s.max(1.0)).max(0.0), w, s.max(1.0)) {
        pixmap.fill_rect(line_rect, &paint, Transform::identity(), None);
    }

    // Right-aligned window buttons: Minimize, Maximize/Restore, Close.
    let btn_w = BUTTON_WIDTH_DP as f32 * s;
    let buttons_total_w = btn_w * BUTTON_COUNT as f32;
    let buttons_left = (w - buttons_total_w).max(0.0);
    draw_window_buttons(&mut pixmap, buttons_left, btn_w, h, s, params);

    // Title text left-aligned with ellipsis truncation before buttons.
    let pad_x = 12.0 * s;
    let max_text_x = (buttons_left - 8.0 * s).max(pad_x);
    let text_rgb = if params.active {
        [0xFB, 0xEC, 0xEF]
    } else {
        [0xA8, 0x8E, 0xA0]
    };
    let display_title = if params.title.is_empty() {
        "Application"
    } else {
        params.title
    };
    draw_title_text(
        &mut pixmap,
        fonts,
        display_title,
        pad_x,
        max_text_x,
        h,
        s,
        text_rgb,
    );

    Some(pixmap.take())
}

fn draw_window_buttons(
    pixmap: &mut Pixmap,
    buttons_left: f32,
    btn_w: f32,
    h: f32,
    s: f32,
    params: &TitlebarRenderParams<'_>,
) {
    let icon_color = if params.active {
        Color::from_rgba8(0xFB, 0xEC, 0xEF, 0xE6)
    } else {
        Color::from_rgba8(0xA8, 0x8E, 0xA0, 0xCC)
    };
    let stroke = Stroke {
        width: (1.5 * s).max(1.2),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    for (idx, btn) in [SsdButton::Minimize, SsdButton::Maximize, SsdButton::Close]
        .into_iter()
        .enumerate()
    {
        let cx = buttons_left + idx as f32 * btn_w + btn_w * 0.5;
        let cy = h * 0.5;
        if params.hover == btn {
            let mut hp = Paint {
                anti_alias: true,
                ..Paint::default()
            };
            hp.set_color(if btn == SsdButton::Close {
                Color::from_rgba8(0xD9, 0x38, 0x60, 0xEB)
            } else {
                Color::from_rgba8(0xFF, 0xFF, 0xFF, 0x24)
            });
            let r = (10.5 * s).min(h * 0.40);
            if let Some(circle) = PathBuilder::from_circle(cx, cy, r) {
                pixmap.fill_path(&circle, &hp, FillRule::Winding, Transform::identity(), None);
            }
        }
        draw_button_glyph(
            pixmap,
            btn,
            cx,
            cy,
            s,
            params.maximized,
            if params.hover == btn && btn == SsdButton::Close {
                Color::WHITE
            } else {
                icon_color
            },
            &stroke,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_button_glyph(
    pixmap: &mut Pixmap,
    btn: SsdButton,
    cx: f32,
    cy: f32,
    s: f32,
    maximized: bool,
    color: Color,
    stroke: &Stroke,
) {
    let mut ip = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    ip.set_color(color);
    let half = 4.5 * s;
    let mut pb = PathBuilder::new();
    match btn {
        SsdButton::Minimize => {
            pb.move_to(cx - half, cy + 2.0 * s);
            pb.line_to(cx + half, cy + 2.0 * s);
        }
        SsdButton::Maximize => {
            if maximized {
                let off = 1.6 * s;
                if let Some(r) =
                    Rect::from_ltrb(cx - half, cy - half + off, cx + half - off, cy + half)
                {
                    pb.push_rect(r);
                }
                pb.move_to(cx - half + off, cy - half);
                pb.line_to(cx + half, cy - half);
                pb.line_to(cx + half, cy + half - off);
            } else if let Some(r) = Rect::from_ltrb(cx - half, cy - half, cx + half, cy + half) {
                pb.push_rect(r);
            }
        }
        SsdButton::Close => {
            pb.move_to(cx - half, cy - half);
            pb.line_to(cx + half, cy + half);
            pb.move_to(cx + half, cy - half);
            pb.line_to(cx - half, cy + half);
        }
        SsdButton::None => {}
    }
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &ip, stroke, Transform::identity(), None);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_title_text(
    pixmap: &mut Pixmap,
    fonts: &mut SsdFontBank,
    title: &str,
    start_x: f32,
    max_x: f32,
    bar_h: f32,
    scale: f32,
    rgb: [u8; 3],
) {
    if max_x <= start_x + 4.0 {
        return;
    }
    if !fonts.has_any_font() {
        draw_fallback_ascii_text(pixmap, title, start_x, max_x, bar_h, scale, rgb);
        return;
    }
    let font_px = (13.0 * scale).clamp(10.0, bar_h * 0.65);
    let baseline = (bar_h + font_px * 0.72) * 0.5;
    let ellipsis_w = fonts
        .rasterize_char('.', font_px)
        .map_or(font_px * 0.9, |(m, _)| m.advance_width * 3.0);

    let mut pen_x = start_x;
    let chars: Vec<char> = title.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        let Some((metrics, bitmap)) = fonts.rasterize_char(ch, font_px) else {
            continue;
        };
        let has_more = idx + 1 < chars.len();
        let limit = if has_more { max_x - ellipsis_w } else { max_x };
        if pen_x + metrics.advance_width > limit {
            for _ in 0..3 {
                if let Some((dm, db)) = fonts.rasterize_char('.', font_px) {
                    if pen_x + dm.advance_width > max_x {
                        break;
                    }
                    blend_glyph(pixmap, &dm, &db, pen_x, baseline, rgb);
                    pen_x += dm.advance_width;
                }
            }
            break;
        }
        blend_glyph(pixmap, &metrics, &bitmap, pen_x, baseline, rgb);
        pen_x += metrics.advance_width;
    }
}

fn blend_glyph(
    pixmap: &mut Pixmap,
    metrics: &fontdue::Metrics,
    bitmap: &[u8],
    pen_x: f32,
    baseline: f32,
    rgb: [u8; 3],
) {
    if metrics.width == 0 || metrics.height == 0 {
        return;
    }
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let gx0 = (pen_x + metrics.xmin as f32).round() as i32;
    let gy0 = (baseline - (metrics.height as f32 + metrics.ymin as f32)).round() as i32;
    let data = pixmap.data_mut();
    for row in 0..metrics.height {
        let dst_y = gy0 + row as i32;
        if dst_y < 0 || dst_y >= ph {
            continue;
        }
        for col in 0..metrics.width {
            let dst_x = gx0 + col as i32;
            if dst_x < 0 || dst_x >= pw {
                continue;
            }
            let cov = bitmap[row * metrics.width + col] as u32;
            if cov == 0 {
                continue;
            }
            let idx = ((dst_y * pw + dst_x) as usize) * 4;
            let inv = 255 - cov;
            data[idx] = ((u32::from(rgb[0]) * cov + u32::from(data[idx]) * inv) / 255) as u8;
            data[idx + 1] =
                ((u32::from(rgb[1]) * cov + u32::from(data[idx + 1]) * inv) / 255) as u8;
            data[idx + 2] =
                ((u32::from(rgb[2]) * cov + u32::from(data[idx + 2]) * inv) / 255) as u8;
            data[idx + 3] = (cov + (u32::from(data[idx + 3]) * inv) / 255).min(255) as u8;
        }
    }
}

/// Minimal crisp 3x5 pixel fallback used only in host unit tests when no TTF is supplied.
fn draw_fallback_ascii_text(
    pixmap: &mut Pixmap,
    title: &str,
    start_x: f32,
    max_x: f32,
    bar_h: f32,
    scale: f32,
    rgb: [u8; 3],
) {
    let cell = (2.0 * scale).round().max(1.0) as i32;
    let mut x = start_x.round() as i32;
    let y0 = ((bar_h - (5 * cell) as f32) * 0.5).round() as i32;
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();
    for ch in title.chars() {
        if (x + 4 * cell) as f32 > max_x {
            break;
        }
        if !ch.is_whitespace() {
            for dy in 0..(5 * cell) {
                let py = y0 + dy;
                if py < 0 || py >= ph {
                    continue;
                }
                for dx in 0..(3 * cell) {
                    let px = x + dx;
                    if px < 0 || px >= pw {
                        continue;
                    }
                    let idx = ((py * pw + px) as usize) * 4;
                    data[idx] = rgb[0];
                    data[idx + 1] = rgb[1];
                    data[idx + 2] = rgb[2];
                    data[idx + 3] = 255;
                }
            }
        }
        x += 4 * cell;
    }
}

fn top_rounded_rect_path(w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if r <= 0.5 {
        return Rect::from_xywh(0.0, 0.0, w, h).map(PathBuilder::from_rect);
    }
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, h);
    pb.line_to(0.0, r);
    pb.cubic_to(0.0, r - k, r - k, 0.0, r, 0.0);
    pb.line_to(w - r, 0.0);
    pb.cubic_to(w - r + k, 0.0, w, r - k, w, r);
    pb.line_to(w, h);
    pb.close();
    pb.finish()
}

/// Maps logical titlebar-local `(lx, ly)` to which SSD button (if any) lies beneath it.
pub fn titlebar_button_at(width_dp: i32, local_x: f64, local_y: f64) -> SsdButton {
    if local_y < 0.0 || local_y >= f64::from(SSD_TITLEBAR_HEIGHT) {
        return SsdButton::None;
    }
    let total = BUTTON_WIDTH_DP * BUTTON_COUNT;
    let buttons_left = (width_dp - total).max(0);
    if local_x < f64::from(buttons_left) || local_x >= f64::from(width_dp) {
        return SsdButton::None;
    }
    let idx = ((local_x - f64::from(buttons_left)) / f64::from(BUTTON_WIDTH_DP)).floor() as i32;
    match idx {
        0 => SsdButton::Minimize,
        1 => SsdButton::Maximize,
        2 => SsdButton::Close,
        _ => SsdButton::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssd_render_produces_valid_rgba_pixels() {
        let mut fonts = SsdFontBank::new(TitlebarFontConfig::default());
        let floating = render_titlebar_rgba8(
            &mut fonts,
            &TitlebarRenderParams {
                phys_w: 320,
                phys_h: 32,
                scale: 1.0,
                title: "Terminal 123",
                active: true,
                maximized: false,
                floating: true,
                hover: SsdButton::Close,
            },
        )
        .expect("render floating titlebar");
        assert_eq!(floating.len(), 320 * 32 * 4);
        assert_eq!(floating[3], 0);
        let mid = (16 * 320 + 160) * 4;
        assert_eq!(floating[mid + 3], 0xF5);

        let maximized = render_titlebar_rgba8(
            &mut fonts,
            &TitlebarRenderParams {
                phys_w: 48,
                phys_h: 32,
                scale: 1.0,
                title: "Very Long Title Truncated",
                active: false,
                maximized: true,
                floating: false,
                hover: SsdButton::None,
            },
        )
        .expect("render maximized titlebar");
        assert_eq!(maximized.len(), 48 * 32 * 4);
        assert_eq!(maximized[3], 0xFF);
    }
}

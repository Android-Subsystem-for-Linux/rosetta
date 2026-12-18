//! Session D-Bus receiver (`org.asl.CursorTracker`) and KWin 6 script loader paired with
//! `kwin_im`'s invisible 1x1 `zwp_input_panel_surface_v1` overlay probe.

use std::path::Path;
use std::time::Duration;

use tokio::sync::mpsc;
use zbus::connection::Builder;

use crate::proto::CursorRect;

const SCRIPT_PATH: &str = "/mnt/asl/opt/graphics/share/kwin/asl-cursor-tracker.js";
const PLUGIN_NAME: &str = "asl_cursor_tracker";
const DEFAULT_CARET_HEIGHT_LOGICAL: i32 = 24;
const LOAD_RETRIES: u32 = 30;

/// Converts the global position of the 1x1 transparent overlay panel (placed immediately below
/// KWin's `cursorRectangle`) into a normalized display-space cursor bounding box.
pub(crate) fn overlay_panel_to_cursor_rect(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    screen_w: i32,
    screen_h: i32,
) -> Option<CursorRect> {
    if w <= 0 || h <= 0 || screen_w <= 0 || screen_h <= 0 {
        return None;
    }
    let bottom = y.clamp(0, screen_h);
    let caret_h = h.max(DEFAULT_CARET_HEIGHT_LOGICAL).min(screen_h);
    let top = (bottom - caret_h).max(0);
    let effective_h = (bottom - top).max(caret_h.min(screen_h - top));
    let clamped_x = x.clamp(0, screen_w - 1);
    let effective_w = w.max(2).min(screen_w - clamped_x);
    CursorRect::from_display_coords(clamped_x, top, effective_w, effective_h, screen_w, screen_h)
}

pub(crate) async fn run_kwin_cursor_tracker(cursor_tx: mpsc::UnboundedSender<CursorRect>) {
    let debug = std::env::var_os("ASL_AGENT_DEBUG").is_some();

    struct CursorTrackerIface {
        cursor_tx: mpsc::UnboundedSender<CursorRect>,
        debug: bool,
    }

    #[zbus::interface(name = "org.asl.CursorTracker")]
    impl CursorTrackerIface {
        fn report_cursor(&self, x: i32, y: i32, w: i32, h: i32, screen_w: i32, screen_h: i32) {
            if self.debug {
                eprintln!(
                    "asl-guest-agent: kwin_im cursor_overlay=({x},{y},{w},{h}) screen=({screen_w},{screen_h})"
                );
            }
            if let Some(rect) = overlay_panel_to_cursor_rect(x, y, w, h, screen_w, screen_h) {
                let _ = self.cursor_tx.send(rect);
            }
        }
    }

    let Ok(conn) = Builder::session()
        .name("org.asl.CursorTracker")
        .serve_at(
            "/org/asl/CursorTracker",
            CursorTrackerIface { cursor_tx, debug },
        )
        .build()
        .await
    else {
        return;
    };

    if Path::new(SCRIPT_PATH).is_file() {
        load_kwin_script(&conn, debug).await;
    }

    std::future::pending::<()>().await;
}

async fn load_kwin_script(conn: &zbus::Connection, debug: bool) {
    for _ in 0..LOAD_RETRIES {
        let _ = conn
            .call_method(
                Some("org.kde.KWin"),
                "/Scripting",
                Some("org.kde.kwin.Scripting"),
                "unloadScript",
                &(PLUGIN_NAME,),
            )
            .await;
        if let Ok(reply) = conn
            .call_method(
                Some("org.kde.KWin"),
                "/Scripting",
                Some("org.kde.kwin.Scripting"),
                "loadScript",
                &(SCRIPT_PATH, PLUGIN_NAME),
            )
            .await
            && let Ok(id) = reply.body().deserialize::<i32>()
            && id >= 0
        {
            let path = format!("/Scripting/Script{id}");
            if conn
                .call_method(
                    Some("org.kde.KWin"),
                    path.as_str(),
                    Some("org.kde.kwin.Script"),
                    "run",
                    &(),
                )
                .await
                .is_ok()
            {
                if debug {
                    eprintln!("asl-guest-agent: loaded KWin cursor tracker script {path}");
                }
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_panel_maps_bottom_anchor_to_normalized_caret_box() {
        let rect = overlay_panel_to_cursor_rect(108, 1080, 1, 1, 540, 1200).expect("valid");
        assert!((rect.x - 0.2).abs() < 1e-5);
        assert!(((rect.y + rect.h) - 0.9).abs() < 1e-5);
        assert!(rect.h > 0.01);

        // Edge case: overlay placed at y = 0 still yields a valid non-empty caret box at top.
        let top = overlay_panel_to_cursor_rect(10, 0, 1, 1, 540, 1200).expect("valid top");
        assert_eq!(top.y, 0.0);
        assert!(top.h > 0.01);
        // Zero-sized unmapped KWin overlay placeholder `(0, 22, 0, 0)` must be ignored.
        assert!(overlay_panel_to_cursor_rect(0, 22, 0, 0, 831, 1846).is_none());
        assert!(overlay_panel_to_cursor_rect(10, 10, 1, 1, 0, 1200).is_none());
    }
}

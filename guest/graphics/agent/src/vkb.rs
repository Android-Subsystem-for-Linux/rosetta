//! `zwp_virtual_keyboard_v1` fallback for Wayland surfaces that do not support `text-input-v3`
//! (e.g. legacy terminals, SDL apps, games) when the user explicitly opens Android's soft keyboard
//! and commits text or deletes characters.
//!
//! Dynamically synthesizes a minimal XKB v1 keymap mapping `BackSpace`, `Return`, `Tab`, plus up
//! to `MAX_DYNAMIC_SLOTS` Unicode `UXXXX` keysyms so ASCII, CJK, and Emoji codepoints can be typed
//! cleanly without modifier races or `libxkbcommon`.

use std::fmt::Write as _;

pub const EVDEV_BACKSPACE: u32 = 14;
pub const EVDEV_TAB: u32 = 15;
pub const EVDEV_RETURN: u32 = 28;
const DYNAMIC_EVDEV_BASE: u32 = 30;
const XKB_KEYCODE_OFFSET: u32 = 8;
pub const MAX_DYNAMIC_SLOTS: usize = 200;

/// Builds a NUL-terminated XKB v1 keymap containing fixed control keys (`BackSpace`, `Return`,
/// `Tab`) plus one `UXXXX` keysym entry per character in `dynamic_chars`.
pub fn build_xkb_keymap(dynamic_chars: &[char]) -> Vec<u8> {
    let count = dynamic_chars.len().min(MAX_DYNAMIC_SLOTS);
    let max_keycode = DYNAMIC_EVDEV_BASE + XKB_KEYCODE_OFFSET + count as u32;

    let mut out = String::with_capacity(512 + count * 48);
    out.push_str("xkb_keymap {\n");
    let _ = writeln!(
        out,
        "xkb_keycodes \"asl_vkb\" {{\n  minimum = 8;\n  maximum = {max_keycode};"
    );
    let _ = writeln!(out, "  <BKSP> = {};", EVDEV_BACKSPACE + XKB_KEYCODE_OFFSET);
    let _ = writeln!(out, "  <TAB>  = {};", EVDEV_TAB + XKB_KEYCODE_OFFSET);
    let _ = writeln!(out, "  <RTRN> = {};", EVDEV_RETURN + XKB_KEYCODE_OFFSET);
    for idx in 0..count {
        let kc = DYNAMIC_EVDEV_BASE + XKB_KEYCODE_OFFSET + idx as u32;
        let _ = writeln!(out, "  <D{idx:03}> = {kc};");
    }
    out.push_str("};\n");
    out.push_str(
        "xkb_types \"asl_vkb\" {\n  type \"ONE_LEVEL\" {\n    modifiers = none;\n    level_name[Level1] = \"Any\";\n  };\n};\n",
    );
    out.push_str("xkb_compatibility \"asl_vkb\" {\n  interpret.repeat = False;\n};\n");
    out.push_str("xkb_symbols \"asl_vkb\" {\n  key.type = \"ONE_LEVEL\";\n");
    out.push_str("  key <BKSP> { [ BackSpace ] };\n");
    out.push_str("  key <TAB>  { [ Tab ] };\n");
    out.push_str("  key <RTRN> { [ Return ] };\n");
    for (idx, &ch) in dynamic_chars.iter().take(count).enumerate() {
        let cp = ch as u32;
        let _ = writeln!(out, "  key <D{idx:03}> {{ [ U{cp:04X} ] }};");
    }
    out.push_str("};\n};\n\0");
    out.into_bytes()
}

/// Resolves the evdev keycode for a character, registering it in `slots` if not already present.
/// Returns `(evdev_keycode, needs_keymap_upload)`.
pub fn resolve_char_slot(slots: &mut Vec<char>, ch: char) -> (u32, bool) {
    match ch {
        '\u{0008}' => return (EVDEV_BACKSPACE, false),
        '\t' => return (EVDEV_TAB, false),
        '\n' | '\r' => return (EVDEV_RETURN, false),
        _ => {}
    }
    if let Some(pos) = slots.iter().position(|&c| c == ch) {
        return (DYNAMIC_EVDEV_BASE + pos as u32, false);
    }
    if slots.len() >= MAX_DYNAMIC_SLOTS {
        slots.clear();
    }
    let idx = slots.len();
    slots.push(ch);
    (DYNAMIC_EVDEV_BASE + idx as u32, true)
}

#[cfg(target_os = "linux")]
pub struct VirtualKeyboard {
    vk: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    slots: Vec<char>,
    history: crate::proto::CommittedHistory,
    keymap_uploaded: bool,
    start: std::time::Instant,
}

#[cfg(target_os = "linux")]
impl VirtualKeyboard {
    pub fn new(
        vk: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    ) -> Self {
        Self {
            vk,
            slots: Vec::new(),
            history: crate::proto::CommittedHistory::default(),
            keymap_uploaded: false,
            start: std::time::Instant::now(),
        }
    }

    pub fn send_ime_update(&mut self, upd: &crate::proto::ImeUpdate) {
        if upd.delete_before_utf16 == 0 && upd.commit_text.is_empty() {
            return;
        }
        // Pre-register every unique character from this commit so we upload at most one keymap per
        // batch (unless a single commit exceeds MAX_DYNAMIC_SLOTS distinct characters).
        let unique_needed: usize = upd
            .commit_text
            .chars()
            .filter(|ch| !matches!(ch, '\u{0008}' | '\t' | '\n' | '\r'))
            .filter(|ch| !self.slots.contains(ch))
            .count();
        if self.slots.len() + unique_needed > MAX_DYNAMIC_SLOTS {
            self.slots.clear();
            self.keymap_uploaded = false;
        }

        let mut dirty = !self.keymap_uploaded;
        let backspaces = self
            .history
            .delete_utf16_to_backspaces(upd.delete_before_utf16, 64);
        let mut keycodes = Vec::with_capacity(backspaces + upd.commit_text.chars().count());
        keycodes.resize(backspaces, EVDEV_BACKSPACE);
        for ch in upd.commit_text.chars() {
            if self.slots.len() >= MAX_DYNAMIC_SLOTS
                && !matches!(ch, '\u{0008}' | '\t' | '\n' | '\r')
                && !self.slots.contains(&ch)
            {
                // Flush already-queued keycodes under the current keymap before rotating slots.
                if dirty {
                    self.upload_keymap();
                    dirty = false;
                }
                for kc in keycodes.drain(..) {
                    self.tap_key(kc);
                }
                self.slots.clear();
            }
            let (kc, added) = resolve_char_slot(&mut self.slots, ch);
            if added {
                dirty = true;
            }
            keycodes.push(kc);
        }

        if dirty {
            self.upload_keymap();
        }
        for kc in keycodes {
            self.tap_key(kc);
        }
        self.history.record_commit(&upd.commit_text);
    }

    fn upload_keymap(&mut self) {
        use std::os::fd::AsFd;
        use wayland_client::protocol::wl_keyboard::KeymapFormat;

        let bytes = build_xkb_keymap(&self.slots);
        let Some(file) = crate::wl_shm_buf::write_memfd(c"asl-vkb-keymap", &bytes) else {
            return;
        };
        self.vk
            .keymap(KeymapFormat::XkbV1 as u32, file.as_fd(), bytes.len() as u32);
        self.vk.modifiers(0, 0, 0, 0);
        self.keymap_uploaded = true;
    }

    fn tap_key(&self, evdev_key: u32) {
        let ts = self.start.elapsed().as_millis() as u32;
        self.vk.key(ts, evdev_key, 1);
        self.vk.key(ts, evdev_key, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xkb_keymap_encodes_control_ascii_cjk_and_emoji_keysyms() {
        let mut slots = Vec::new();
        let (k_a, added_a) = resolve_char_slot(&mut slots, 'A');
        let (k_zh, added_zh) = resolve_char_slot(&mut slots, '你');
        let (k_em, added_em) = resolve_char_slot(&mut slots, '🚀');
        let (k_a2, added_a2) = resolve_char_slot(&mut slots, 'A');
        assert!(added_a && added_zh && added_em && !added_a2);
        assert_eq!(k_a, k_a2);
        assert_ne!(k_a, k_zh);
        assert_ne!(k_zh, k_em);
        assert_eq!(resolve_char_slot(&mut slots, '\n'), (EVDEV_RETURN, false));
        assert_eq!(resolve_char_slot(&mut slots, '\t'), (EVDEV_TAB, false));

        let raw = build_xkb_keymap(&slots);
        assert_eq!(raw.last(), Some(&0));
        let text = std::str::from_utf8(&raw[..raw.len() - 1]).unwrap();
        assert!(text.contains("BackSpace"));
        assert!(text.contains("U0041"));
        assert!(text.contains("U4F60"));
        assert!(text.contains("U1F680"));
    }

    #[test]
    fn slot_table_rotates_cleanly_past_capacity() {
        let mut slots = Vec::new();
        for i in 0..(MAX_DYNAMIC_SLOTS + 5) {
            let ch = char::from_u32(0x4E00 + i as u32).unwrap();
            let (kc, added) = resolve_char_slot(&mut slots, ch);
            assert!(added);
            assert!(kc >= DYNAMIC_EVDEV_BASE && kc < DYNAMIC_EVDEV_BASE + MAX_DYNAMIC_SLOTS as u32);
        }
        assert_eq!(slots.len(), 5);
    }

    #[test]
    fn committed_history_deletes_surrogate_pair_with_single_backspace() {
        let mut history = crate::proto::CommittedHistory::default();
        history.record_commit("hi🚀");
        // Deleting '🚀' is 2 UTF-16 code units, which must map to 1 BackSpace, not 2.
        assert_eq!(history.delete_utf16_to_backspaces(2, 64), 1);
        // Deleting "hi" next maps to 2 BackSpaces.
        assert_eq!(history.delete_utf16_to_backspaces(2, 64), 2);

        // Mixed ASCII + surrogate pair in one autocorrect replacement ("a🚀b" -> 4 UTF-16 units).
        history.record_commit("a🚀b");
        assert_eq!(history.delete_utf16_to_backspaces(3, 64), 2);
        assert_eq!(history.delete_utf16_to_backspaces(1, 64), 1);

        // Deleting past tracked history falls back 1:1 and stays capped.
        assert_eq!(history.delete_utf16_to_backspaces(100, 64), 64);
    }
}

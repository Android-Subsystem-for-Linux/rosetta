//! Pure-Rust `GameTextInput` Option B diff engine bridging Android IME states to Wayland
//! `zwp_text_input_v3` preedit/commit/delete packets (and ASCII/Backspace evdev fallback when no
//! guest text-input focus is active or sticky modifiers are held).

use crate::evdev::encode_ime_commit_packet;

/// Leading sentinel character kept in `GameTextInput`'s buffer so tapping Backspace at the start
/// of an empty guest field produces a measurable deletion instead of being swallowed by Android.
pub const IME_SENTINEL: &str = "\u{200B}";
const IME_SENTINEL_CHAR: char = '\u{200B}';
const MAX_IDLE_BUFFER_BYTES: usize = 256;

// Wayland `zwp_text_input_v3` content_purpose values.
const PURPOSE_DIGITS: i32 = 2;
const PURPOSE_NUMBER: i32 = 3;
const PURPOSE_PHONE: i32 = 4;
const PURPOSE_URL: i32 = 5;
const PURPOSE_EMAIL: i32 = 6;
const PURPOSE_PASSWORD: i32 = 9;
const PURPOSE_PIN: i32 = 10;

// Matching `GameTextInputType` / `GameTextInputActionType` / `GameTextInputImeOptions` bitmasks.
const TYPE_CLASS_TEXT: u32 = 0x0000_0001;
const TYPE_CLASS_NUMBER: u32 = 0x0000_0002;
const TYPE_CLASS_PHONE: u32 = 0x0000_0003;
const TYPE_TEXT_VARIATION_URI: u32 = 0x0000_0010;
const TYPE_TEXT_VARIATION_EMAIL_ADDRESS: u32 = 0x0000_0020;
const TYPE_TEXT_VARIATION_PASSWORD: u32 = 0x0000_0080;
const TYPE_TEXT_FLAG_NO_SUGGESTIONS: u32 = 0x0008_0000;
const TYPE_NUMBER_VARIATION_PASSWORD: u32 = 0x0000_0010;
const TYPE_NUMBER_FLAG_DECIMAL: u32 = 0x0000_2000;

const IME_ACTION_NONE: u32 = 0x0000_0001;
const IME_FLAG_NO_FULLSCREEN: u32 = 0x0200_0000;
const IME_FLAG_NO_EXTRACT_UI: u32 = 0x1000_0000;

/// Mapped `GameActivity_setImeEditorInfo` arguments for a Wayland `content_purpose`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImeEditorConfig {
    pub input_type: u32,
    pub action_id: u32,
    pub ime_options: u32,
}

/// Output actions produced by diffing one `GameTextInputState` snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeDiffActions {
    pub ime_packets: Vec<Vec<u8>>,
    pub ascii_fallback: Vec<String>,
    pub backspace_count: usize,
    pub reset_to_sentinel: bool,
}

/// Snapshot decoded from `GameTextInputState` (standard UTF-8 text + UTF-16 code-unit spans).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextInputSnapshot {
    pub text: String,
    pub sel_start_u16: i32,
    pub sel_end_u16: i32,
    pub comp_start_u16: i32,
    pub comp_end_u16: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SentinelReset {
    None,
    /// `ShowSoftKeyboard` replaced the Android buffer; baseline was cleared to `IME_SENTINEL`.
    Hard,
    /// `process_state` requested a background `push_sentinel_state` after hitting the idle buffer
    /// cap or deleting through the sentinel; `self.committed` keeps tracking pre-reset UI events
    /// until the sentinel echo arrives so in-flight keystrokes are neither dropped nor duplicated.
    Soft,
}

pub struct ImeEngine {
    guest_ime_active: bool,
    content_purpose: i32,
    committed: String,
    last_preedit: String,
    sentinel_reset: SentinelReset,
}

impl Default for ImeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ImeEngine {
    pub fn new() -> Self {
        Self {
            guest_ime_active: false,
            content_purpose: 0,
            committed: IME_SENTINEL.to_owned(),
            last_preedit: String::new(),
            sentinel_reset: SentinelReset::None,
        }
    }

    pub fn is_guest_ime_active(&self) -> bool {
        self.guest_ime_active
    }

    pub fn content_purpose(&self) -> i32 {
        self.content_purpose
    }

    pub fn set_guest_state(&mut self, active: bool, content_purpose: i32) -> bool {
        let purpose_changed = self.content_purpose != content_purpose;
        self.guest_ime_active = active;
        self.content_purpose = content_purpose;
        purpose_changed
    }

    /// Resets internal baseline before calling `GameActivity_setTextInputState` with sentinel.
    pub fn mark_reset_to_sentinel(&mut self) {
        self.committed.clear();
        self.committed.push_str(IME_SENTINEL);
        self.last_preedit.clear();
        self.sentinel_reset = SentinelReset::Hard;
    }

    /// Maps Wayland `zwp_text_input_v3` `content_purpose` to `GameActivity_setImeEditorInfo` args.
    pub fn editor_config(content_purpose: i32) -> ImeEditorConfig {
        let input_type = match content_purpose {
            PURPOSE_DIGITS => TYPE_CLASS_NUMBER,
            PURPOSE_NUMBER => TYPE_CLASS_NUMBER | TYPE_NUMBER_FLAG_DECIMAL,
            PURPOSE_PHONE => TYPE_CLASS_PHONE,
            PURPOSE_URL => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_URI,
            PURPOSE_EMAIL => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_EMAIL_ADDRESS,
            PURPOSE_PASSWORD => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_PASSWORD,
            PURPOSE_PIN => TYPE_CLASS_NUMBER | TYPE_NUMBER_VARIATION_PASSWORD,
            _ => TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_NO_SUGGESTIONS,
        };
        ImeEditorConfig {
            input_type,
            action_id: IME_ACTION_NONE,
            ime_options: IME_FLAG_NO_FULLSCREEN | IME_FLAG_NO_EXTRACT_UI | IME_ACTION_NONE,
        }
    }

    /// Diffs a new `GameTextInputState` against the last committed/preedit state and emits the
    /// corresponding `zwp_text_input_v3` or evdev fallback actions.
    pub fn process_state(
        &mut self,
        snap: &TextInputSnapshot,
        has_sticky_modifiers: bool,
    ) -> ImeDiffActions {
        let mut out = ImeDiffActions::default();

        let (comp_start, comp_end) =
            resolve_composing_bytes(&snap.text, snap.comp_start_u16, snap.comp_end_u16);
        let has_composing = comp_start < comp_end;

        let is_sentinel_echo = !has_composing
            && snap.text == IME_SENTINEL
            && snap.sel_start_u16 == 1
            && snap.sel_end_u16 == 1;
        if self.sentinel_reset != SentinelReset::None && is_sentinel_echo {
            self.committed.clear();
            self.committed.push_str(IME_SENTINEL);
            self.last_preedit.clear();
            self.sentinel_reset = SentinelReset::None;
            return out;
        }
        if self.sentinel_reset == SentinelReset::Hard {
            self.sentinel_reset = SentinelReset::None;
        }

        let new_preedit = if has_composing {
            &snap.text[comp_start..comp_end]
        } else {
            ""
        };
        let new_committed = if has_composing {
            let mut s = String::with_capacity(snap.text.len() - (comp_end - comp_start));
            s.push_str(&snap.text[..comp_start]);
            s.push_str(&snap.text[comp_end..]);
            s
        } else {
            snap.text.clone()
        };

        // Strip unsent `\u{200B}` sentinels before computing the prefix diff so full-buffer
        // replacements that drop the sentinel do not over-delete by 1 UTF-16 unit / character.
        let mut prev_clean = self.committed.replace(IME_SENTINEL, "");
        let next_clean = new_committed.replace(IME_SENTINEL, "");
        let mut common_bytes = common_prefix_bytes(&prev_clean, &next_clean);

        // If `GameTextInput` coalesced our async `Soft` sentinel reset with a new keystroke on the
        // UI thread before firing `onTextInputEvent`:
        // 1. After an empty-buffer reset, seeing the sentinel reappear proves the reset already
        //    ran, so clear `Soft` immediately so a later backspace back to sentinel is not eaten.
        // 2. After an over-cap (>256B) reset, a fresh sentinel-prefixed buffer much shorter than
        //    `prev_clean` proves the reset ran even if the first typed char matches `prev_clean`.
        if self.sentinel_reset == SentinelReset::Soft && snap.text.starts_with(IME_SENTINEL) {
            if self.committed.is_empty() {
                self.sentinel_reset = SentinelReset::None;
            } else if prev_clean.len() > MAX_IDLE_BUFFER_BYTES
                && next_clean.len().saturating_mul(2) < prev_clean.len()
            {
                prev_clean.clear();
                common_bytes = 0;
                self.sentinel_reset = SentinelReset::None;
            }
        }

        let removed_clean = &prev_clean[common_bytes..];
        let inserted_clean = &next_clean[common_bytes..];
        let sentinel_deleted = prev_clean.is_empty()
            && next_clean.is_empty()
            && new_committed.is_empty()
            && !has_composing
            && self.committed.contains(IME_SENTINEL_CHAR);
        let del_before_u16 = removed_clean.encode_utf16().count() as i32;
        let del_before_chars = removed_clean.chars().count() + usize::from(sentinel_deleted);
        let preedit_changed = new_preedit != self.last_preedit;
        let clearing_preedit = !self.last_preedit.is_empty() && new_preedit.is_empty();

        // 1. Handle deletions of previously committed text (Backspace / correction).
        // Pure deletions emit `KEY_BACKSPACE` even when `zwp_text_input_v3` is active so terminals
        // (VTE/kgx, which never expose surrounding text) and GTK/Qt text fields all handle
        // Backspace identically; in-place IME replacements combine `delete_surrounding_text` with
        // the replacement commit in one atomic packet.
        let atomic_ime_replace = del_before_u16 > 0
            && self.guest_ime_active
            && !inserted_clean.is_empty()
            && !(has_sticky_modifiers && inserted_clean.is_ascii());
        if del_before_u16 > 0 && self.guest_ime_active && !inserted_clean.is_empty() {
            if !atomic_ime_replace {
                out.ime_packets.push(encode_ime_commit_packet(
                    "",
                    "",
                    clearing_preedit,
                    del_before_u16,
                    0,
                ));
            }
        } else if del_before_chars > 0 {
            if clearing_preedit {
                out.ime_packets
                    .push(encode_ime_commit_packet("", "", true, 0, 0));
            }
            out.backspace_count += del_before_chars;
        }

        // 2. Handle newly committed text (ignoring our internal sentinel if somehow re-inserted).
        if !inserted_clean.is_empty() {
            let ascii_only = inserted_clean.is_ascii();
            if has_sticky_modifiers && ascii_only {
                out.ascii_fallback.push(inserted_clean.to_owned());
            } else if self.guest_ime_active || !ascii_only {
                out.ime_packets.push(encode_ime_commit_packet(
                    new_preedit,
                    inserted_clean,
                    new_preedit.is_empty(),
                    if atomic_ime_replace {
                        del_before_u16
                    } else {
                        0
                    },
                    0,
                ));
            } else {
                out.ascii_fallback.push(inserted_clean.to_owned());
            }
        } else if preedit_changed {
            // Pure composing update (e.g. CJK pinyin preedit typed or cancelled).
            if self.guest_ime_active || !new_preedit.is_empty() || clearing_preedit {
                out.ime_packets.push(encode_ime_commit_packet(
                    new_preedit,
                    "",
                    new_preedit.is_empty(),
                    0,
                    0,
                ));
            }
        }

        self.committed = new_committed;
        self.last_preedit.clear();
        self.last_preedit.push_str(new_preedit);

        // Re-arm the sentinel only when no composition is active, no soft reset is already in
        // flight, AND either the user backspaced all the way through the sentinel (empty buffer)
        // or the idle buffer grew past cap. Keep `self.committed` intact until the UI thread echoes
        // the sentinel so queued pre-reset keystrokes diff accurately without duplicating text.
        if !has_composing
            && self.sentinel_reset == SentinelReset::None
            && (self.committed.is_empty() || self.committed.len() > MAX_IDLE_BUFFER_BYTES)
        {
            self.sentinel_reset = SentinelReset::Soft;
            out.reset_to_sentinel = true;
        }
        out
    }

    /// Reconciles a batch-level sentinel reset request against the final buffer state after all
    /// queued snapshots in a single `drain_text_input` batch have been diffed. If a subsequent
    /// snapshot in the same batch inserted fresh text within the idle cap or began a composition,
    /// cancels the deferred soft reset so `push_sentinel_state` does not wipe freshly typed text.
    pub fn finalize_batch_reset(&mut self, reset_requested: bool) -> bool {
        if !reset_requested {
            return false;
        }
        let still_needs_reset = self.last_preedit.is_empty()
            && (self.committed.is_empty() || self.committed.len() > MAX_IDLE_BUFFER_BYTES);
        if !still_needs_reset && self.sentinel_reset == SentinelReset::Soft {
            self.sentinel_reset = SentinelReset::None;
        }
        still_needs_reset
    }

    /// Clears any active preedit when the soft keyboard hides or receives an explicit Enter action.
    pub fn clear_preedit_packet(&mut self) -> Option<Vec<u8>> {
        if self.last_preedit.is_empty() {
            return None;
        }
        self.last_preedit.clear();
        Some(encode_ime_commit_packet("", "", true, 0, 0))
    }
}

/// Decodes JNI Modified UTF-8 (which encodes supplementary Unicode chars such as emoji as CESU-8
/// surrogate pairs and NUL as `0xC0 0x80`) into a valid Rust UTF-8 `String`.
pub fn decode_modified_utf8(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    let mut utf16: Vec<u16> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 < 0x80 {
            utf16.push(u16::from(b0));
            i += 1;
        } else if (b0 & 0xE0) == 0xC0 && i + 1 < bytes.len() {
            let b1 = bytes[i + 1];
            let unit = (u16::from(b0 & 0x1F) << 6) | u16::from(b1 & 0x3F);
            utf16.push(unit);
            i += 2;
        } else if (b0 & 0xF0) == 0xE0 && i + 2 < bytes.len() {
            let b1 = bytes[i + 1];
            let b2 = bytes[i + 2];
            let unit =
                (u16::from(b0 & 0x0F) << 12) | (u16::from(b1 & 0x3F) << 6) | u16::from(b2 & 0x3F);
            utf16.push(unit);
            i += 3;
        } else if (b0 & 0xF8) == 0xF0 && i + 3 < bytes.len() {
            let cp = ((u32::from(b0 & 0x07)) << 18)
                | ((u32::from(bytes[i + 1] & 0x3F)) << 12)
                | ((u32::from(bytes[i + 2] & 0x3F)) << 6)
                | u32::from(bytes[i + 3] & 0x3F);
            if let Some(ch) = char::from_u32(cp) {
                let mut tmp = [0u16; 2];
                utf16.extend_from_slice(ch.encode_utf16(&mut tmp));
            }
            i += 4;
        } else {
            utf16.push(0xFFFD);
            i += 1;
        }
    }
    String::from_utf16_lossy(&utf16)
}

fn utf16_offset_to_utf8_byte(s: &str, utf16_idx: i32) -> usize {
    if utf16_idx <= 0 {
        return 0;
    }
    let target = utf16_idx as usize;
    let mut cur_u16 = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if cur_u16 >= target {
            return byte_idx;
        }
        cur_u16 += ch.len_utf16();
    }
    s.len()
}

fn resolve_composing_bytes(text: &str, start_u16: i32, end_u16: i32) -> (usize, usize) {
    if start_u16 < 0 || end_u16 <= start_u16 {
        return (0, 0);
    }
    let start = utf16_offset_to_utf8_byte(text, start_u16);
    let end = utf16_offset_to_utf8_byte(text, end_u16);
    if start < end && end <= text.len() {
        (start, end)
    } else {
        (0, 0)
    }
}

fn common_prefix_bytes(a: &str, b: &str) -> usize {
    let mut len = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            break;
        }
        len += ca.len_utf8();
    }
    len
}

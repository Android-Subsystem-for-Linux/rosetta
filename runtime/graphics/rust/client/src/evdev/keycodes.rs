//! Android `AKEYCODE_*` -> Linux evdev keycode translation and printable ASCII fallback table.

use super::{
    KEY_BACKSPACE, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_LEFT,
    KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_PAGEDOWN, KEY_PAGEUP, KEY_RIGHT,
    KEY_SPACE, KEY_TAB, KEY_UP,
};

/// Resolves an Android key event to a Linux evdev keycode, preferring hardware `scan_code`.
pub fn key_event_to_evdev(scan_code: i32, key_code: i32) -> u16 {
    if (1..=255).contains(&scan_code) {
        return scan_code as u16;
    }
    android_keycode_to_evdev(key_code)
}

/// Maps Android `AKEYCODE_*` constants to Linux evdev keycodes (matches `LinuxInputCodec`).
/// Pure static lookup table (exceeds 80 lines solely due to 1:1 keycode arms).
pub fn android_keycode_to_evdev(key_code: i32) -> u16 {
    match key_code {
        111 => KEY_ESC, // AKEYCODE_ESCAPE
        8 => 2,         // AKEYCODE_1
        9 => 3,         // AKEYCODE_2
        10 => 4,        // AKEYCODE_3
        11 => 5,        // AKEYCODE_4
        12 => 6,        // AKEYCODE_5
        13 => 7,        // AKEYCODE_6
        14 => 8,        // AKEYCODE_7
        15 => 9,        // AKEYCODE_8
        16 => 10,       // AKEYCODE_9
        7 => 11,        // AKEYCODE_0
        69 => 12,       // AKEYCODE_MINUS
        70 => 13,       // AKEYCODE_EQUALS
        67 => KEY_BACKSPACE,
        61 => KEY_TAB,
        45 => 16, // Q
        51 => 17, // W
        33 => 18, // E
        46 => 19, // R
        48 => 20, // T
        53 => 21, // Y
        49 => 22, // U
        37 => 23, // I
        43 => 24, // O
        44 => 25, // P
        71 => 26, // LEFT_BRACKET
        72 => 27, // RIGHT_BRACKET
        66 => KEY_ENTER,
        113 => KEY_LEFTCTRL,
        29 => 30, // A
        47 => 31, // S
        32 => 32, // D
        34 => 33, // F
        35 => 34, // G
        36 => 35, // H
        38 => 36, // J
        39 => 37, // K
        40 => 38, // L
        74 => 39, // SEMICOLON
        75 => 40, // APOSTROPHE
        68 => 41, // GRAVE
        59 => KEY_LEFTSHIFT,
        73 => 43, // BACKSLASH
        54 => 44, // Z
        52 => 45, // X
        31 => 46, // C
        50 => 47, // V
        30 => 48, // B
        42 => 49, // N
        41 => 50, // M
        55 => 51, // COMMA
        56 => 52, // PERIOD
        76 => 53, // SLASH
        60 => 54, // SHIFT_RIGHT
        155 => 55,
        57 => KEY_LEFTALT,
        62 => KEY_SPACE,
        115 => 58, // CAPS_LOCK
        131 => 59, // F1
        132 => 60,
        133 => 61,
        134 => 62,
        135 => 63,
        136 => 64,
        137 => 65,
        138 => 66,
        139 => 67,
        140 => 68, // F10
        143 => 69, // NUM_LOCK
        116 => 70, // SCROLL_LOCK
        141 => 87, // F11
        142 => 88, // F12
        160 => 96, // NUMPAD_ENTER
        114 => 97, // CTRL_RIGHT
        154 => 98, // NUMPAD_DIVIDE
        120 => 99, // SYSRQ
        58 => 100, // ALT_RIGHT
        122 => KEY_HOME,
        19 => KEY_UP,
        92 => KEY_PAGEUP,
        21 => KEY_LEFT,
        22 => KEY_RIGHT,
        123 => KEY_END,
        20 => KEY_DOWN,
        93 => KEY_PAGEDOWN,
        124 => 110, // INSERT
        112 => KEY_DELETE,
        121 => 119, // BREAK
        117 => KEY_LEFTMETA,
        118 => 126, // META_RIGHT
        82 => 139,  // MENU
        _ => 0,
    }
}

const ALPHA_EVDEV: [u16; 26] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45,
    21, 44,
];

/// Maps printable ASCII characters to `(evdev_code, shift_required)` for non-IME fallback.
pub fn ascii_to_evdev(ch: char) -> Option<(u16, bool)> {
    match ch {
        'a'..='z' => Some((ALPHA_EVDEV[(ch as u8 - b'a') as usize], false)),
        'A'..='Z' => Some((ALPHA_EVDEV[(ch as u8 - b'A') as usize], true)),
        '1'..='9' => Some((2 + u16::from(ch as u8 - b'1'), false)),
        '0' => Some((11, false)),
        '\n' | '\r' => Some((KEY_ENTER, false)),
        '\t' => Some((KEY_TAB, false)),
        ' ' => Some((KEY_SPACE, false)),
        '-' => Some((12, false)),
        '_' => Some((12, true)),
        '=' => Some((13, false)),
        '+' => Some((13, true)),
        '[' => Some((26, false)),
        '{' => Some((26, true)),
        ']' => Some((27, false)),
        '}' => Some((27, true)),
        ';' => Some((39, false)),
        ':' => Some((39, true)),
        '\'' => Some((40, false)),
        '"' => Some((40, true)),
        '`' => Some((41, false)),
        '~' => Some((41, true)),
        '\\' => Some((43, false)),
        '|' => Some((43, true)),
        ',' => Some((51, false)),
        '<' => Some((51, true)),
        '.' => Some((52, false)),
        '>' => Some((52, true)),
        '/' => Some((53, false)),
        '?' => Some((53, true)),
        '!' => Some((2, true)),
        '@' => Some((3, true)),
        '#' => Some((4, true)),
        '$' => Some((5, true)),
        '%' => Some((6, true)),
        '^' => Some((7, true)),
        '&' => Some((8, true)),
        '*' => Some((9, true)),
        '(' => Some((10, true)),
        ')' => Some((11, true)),
        _ => None,
    }
}

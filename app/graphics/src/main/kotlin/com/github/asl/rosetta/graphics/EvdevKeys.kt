package com.github.asl.rosetta.graphics

/** Standard Linux `input-event-codes.h` constants referenced by Compose HUD shortcuts and mouse UI. */
internal object EvdevKeys {
    const val WHEEL_HI_RES_STEP = 120

    const val BTN_LEFT = 0x110
    const val BTN_RIGHT = 0x111
    const val BTN_MIDDLE = 0x112

    const val KEY_ESC = 1
    const val KEY_BACKSPACE = 14
    const val KEY_TAB = 15
    const val KEY_W = 17
    const val KEY_ENTER = 28
    const val KEY_LEFTCTRL = 29
    const val KEY_A = 30
    const val KEY_S = 31
    const val KEY_LEFTSHIFT = 42
    const val KEY_Z = 44
    const val KEY_X = 45
    const val KEY_C = 46
    const val KEY_V = 47
    const val KEY_LEFTALT = 56
    const val KEY_F1 = 59
    const val KEY_F2 = 60
    const val KEY_F3 = 61
    const val KEY_F4 = 62
    const val KEY_F5 = 63
    const val KEY_F6 = 64
    const val KEY_F7 = 65
    const val KEY_F8 = 66
    const val KEY_F9 = 67
    const val KEY_F10 = 68
    const val KEY_F11 = 87
    const val KEY_F12 = 88
    const val KEY_HOME = 102
    const val KEY_UP = 103
    const val KEY_PAGEUP = 104
    const val KEY_LEFT = 105
    const val KEY_RIGHT = 106
    const val KEY_END = 107
    const val KEY_DOWN = 108
    const val KEY_PAGEDOWN = 109
    const val KEY_INSERT = 110
    const val KEY_DELETE = 111
    const val KEY_LEFTMETA = 125

    val MODIFIER_KEYS = listOf(
        "Ctrl" to KEY_LEFTCTRL,
        "Alt" to KEY_LEFTALT,
        "Shift" to KEY_LEFTSHIFT,
        "Win" to KEY_LEFTMETA,
    )

    val QUICK_COMBOS = listOf(
        "Ctrl+C" to intArrayOf(KEY_LEFTCTRL, KEY_C),
        "Ctrl+V" to intArrayOf(KEY_LEFTCTRL, KEY_V),
        "Ctrl+X" to intArrayOf(KEY_LEFTCTRL, KEY_X),
        "Ctrl+Z" to intArrayOf(KEY_LEFTCTRL, KEY_Z),
        "Ctrl+A" to intArrayOf(KEY_LEFTCTRL, KEY_A),
        "Ctrl+S" to intArrayOf(KEY_LEFTCTRL, KEY_S),
        "Alt+Tab" to intArrayOf(KEY_LEFTALT, KEY_TAB),
        "Alt+F4" to intArrayOf(KEY_LEFTALT, KEY_F4),
    )

    val FUNCTION_KEYS = listOf(
        "F1" to KEY_F1,
        "F2" to KEY_F2,
        "F3" to KEY_F3,
        "F4" to KEY_F4,
        "F5" to KEY_F5,
        "F6" to KEY_F6,
        "F7" to KEY_F7,
        "F8" to KEY_F8,
        "F9" to KEY_F9,
        "F10" to KEY_F10,
        "F11" to KEY_F11,
        "F12" to KEY_F12,
    )
}

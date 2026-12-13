package com.github.rosetta.sys.display

import android.view.KeyEvent
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Encodes device-tagged SEQPACKET packets (`[dev_idx: u8, count: u8, reserved: u16]` followed by
 * `count` 24-byte little-endian Linux 64-bit `struct input_event` records) and maps Android key
 * events to Linux evdev keycodes, preferring hardware `KeyEvent.getScanCode()`.
 */
object LinuxInputCodec {
    const val PACKET_HEADER_BYTES = 4
    const val EVENT_SIZE_BYTES = 24
    const val MAX_EVENTS_PER_PACKET = 255
    const val ABS_MAX = 65535
    const val MAX_TOUCH_SLOTS = 10
    const val WHEEL_HI_RES_STEP = 120

    // Virtual evdev device indices matching Sentry `vinput` (`/dev/input/event0..3`).
    const val DEV_TOUCH = 0
    const val DEV_KEYBOARD = 1
    const val DEV_REL_MOUSE = 2
    const val DEV_ABS_MOUSE = 3

    const val EV_SYN = 0x00
    const val EV_KEY = 0x01
    const val EV_REL = 0x02
    const val EV_ABS = 0x03

    const val SYN_REPORT = 0x00

    const val REL_X = 0x00
    const val REL_Y = 0x01
    const val REL_HWHEEL = 0x06
    const val REL_WHEEL = 0x08
    const val REL_WHEEL_HI_RES = 0x0b
    const val REL_HWHEEL_HI_RES = 0x0c

    const val ABS_X = 0x00
    const val ABS_Y = 0x01
    const val ABS_MT_SLOT = 0x2f
    const val ABS_MT_POSITION_X = 0x35
    const val ABS_MT_POSITION_Y = 0x36
    const val ABS_MT_TRACKING_ID = 0x39

    const val BTN_LEFT = 0x110
    const val BTN_RIGHT = 0x111
    const val BTN_MIDDLE = 0x112
    const val BTN_SIDE = 0x113
    const val BTN_EXTRA = 0x114
    const val BTN_TOUCH = 0x14a

    const val KEY_ESC = 1
    const val KEY_BACKSPACE = 14
    const val KEY_TAB = 15
    const val KEY_ENTER = 28
    const val KEY_LEFTCTRL = 29
    const val KEY_LEFTSHIFT = 42
    const val KEY_LEFTALT = 56
    const val KEY_SPACE = 57
    const val KEY_HOME = 102
    const val KEY_UP = 103
    const val KEY_PAGEUP = 104
    const val KEY_LEFT = 105
    const val KEY_RIGHT = 106
    const val KEY_END = 107
    const val KEY_DOWN = 108
    const val KEY_PAGEDOWN = 109
    const val KEY_DELETE = 111
    const val KEY_LEFTMETA = 125

    /** Builder accumulating 24-byte Linux `input_event` records for one virtual evdev device. */
    class Batch(val deviceIdx: Int, initialEvents: Int = 8) {
        private var buffer = ByteBuffer
            .allocate(PACKET_HEADER_BYTES + initialEvents.coerceAtLeast(1) * EVENT_SIZE_BYTES)
            .order(ByteOrder.LITTLE_ENDIAN)
        var eventCount: Int = 0
            private set

        init {
            writeHeader()
        }

        val isEmpty: Boolean
            get() = eventCount == 0

        fun add(type: Int, code: Int, value: Int, timeMs: Long = 0L): Batch {
            check(eventCount < MAX_EVENTS_PER_PACKET) {
                "Input batch exceeded $MAX_EVENTS_PER_PACKET events for device $deviceIdx"
            }
            ensureCapacity(EVENT_SIZE_BYTES)
            val sec = if (timeMs > 0L) timeMs / 1000L else 0L
            val usec = if (timeMs > 0L) (timeMs % 1000L) * 1000L else 0L
            buffer.putLong(sec)
            buffer.putLong(usec)
            buffer.putShort(type.toShort())
            buffer.putShort(code.toShort())
            buffer.putInt(value)
            eventCount++
            return this
        }

        fun syn(timeMs: Long = 0L): Batch = add(EV_SYN, SYN_REPORT, 0, timeMs)

        fun toByteArray(): ByteArray {
            buffer.put(1, eventCount.toByte())
            val out = ByteArray(buffer.position())
            buffer.flip()
            buffer.get(out)
            buffer.clear()
            eventCount = 0
            writeHeader()
            return out
        }

        private fun writeHeader() {
            buffer.put(deviceIdx.toByte())
            buffer.put(0)
            buffer.putShort(0)
        }

        private fun ensureCapacity(needed: Int) {
            if (buffer.remaining() >= needed) return
            val next = ByteBuffer
                .allocate((buffer.capacity() * 2).coerceAtLeast(buffer.position() + needed))
                .order(ByteOrder.LITTLE_ENDIAN)
            buffer.flip()
            next.put(buffer)
            buffer = next
        }
    }

    /** Resolves an Android [KeyEvent] to a Linux evdev keycode, preferring hardware `scanCode`. */
    fun keyEventToEvdev(event: KeyEvent): Int {
        val scan = event.scanCode
        if (scan in 1..255) return scan
        return androidKeyCodeToEvdev(event.keyCode)
    }

    fun androidKeyCodeToEvdev(keyCode: Int): Int = ANDROID_TO_EVDEV[keyCode] ?: 0

    /** Maps a printable ASCII character to `(evdevKeyCode, shiftRequired)` for non-IME fallback. */
    fun asciiToEvdev(ch: Char): Pair<Int, Boolean>? = when (ch) {
        in 'a'..'z' -> ALPHA_EVDEV[ch - 'a'] to false
        in 'A'..'Z' -> ALPHA_EVDEV[ch - 'A'] to true
        in '1'..'9' -> (2 + (ch - '1')) to false
        '0' -> 11 to false
        '\n', '\r' -> KEY_ENTER to false
        '\t' -> KEY_TAB to false
        ' ' -> KEY_SPACE to false
        else -> ASCII_PUNCTUATION[ch]
    }

    private val ALPHA_EVDEV = intArrayOf(
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50,
        49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44,
    )

    private val ASCII_PUNCTUATION: Map<Char, Pair<Int, Boolean>> = mapOf(
        '-' to (12 to false), '_' to (12 to true),
        '=' to (13 to false), '+' to (13 to true),
        '[' to (26 to false), '{' to (26 to true),
        ']' to (27 to false), '}' to (27 to true),
        ';' to (39 to false), ':' to (39 to true),
        '\'' to (40 to false), '"' to (40 to true),
        '`' to (41 to false), '~' to (41 to true),
        '\\' to (43 to false), '|' to (43 to true),
        ',' to (51 to false), '<' to (51 to true),
        '.' to (52 to false), '>' to (52 to true),
        '/' to (53 to false), '?' to (53 to true),
        '!' to (2 to true), '@' to (3 to true),
        '#' to (4 to true), '$' to (5 to true),
        '%' to (6 to true), '^' to (7 to true),
        '&' to (8 to true), '*' to (9 to true),
        '(' to (10 to true), ')' to (11 to true),
    )

    private val ANDROID_TO_EVDEV: Map<Int, Int> = mapOf(
        KeyEvent.KEYCODE_ESCAPE to KEY_ESC,
        KeyEvent.KEYCODE_1 to 2, KeyEvent.KEYCODE_2 to 3, KeyEvent.KEYCODE_3 to 4,
        KeyEvent.KEYCODE_4 to 5, KeyEvent.KEYCODE_5 to 6, KeyEvent.KEYCODE_6 to 7,
        KeyEvent.KEYCODE_7 to 8, KeyEvent.KEYCODE_8 to 9, KeyEvent.KEYCODE_9 to 10,
        KeyEvent.KEYCODE_0 to 11, KeyEvent.KEYCODE_MINUS to 12, KeyEvent.KEYCODE_EQUALS to 13,
        KeyEvent.KEYCODE_DEL to KEY_BACKSPACE, KeyEvent.KEYCODE_TAB to KEY_TAB,
        KeyEvent.KEYCODE_Q to 16, KeyEvent.KEYCODE_W to 17, KeyEvent.KEYCODE_E to 18,
        KeyEvent.KEYCODE_R to 19, KeyEvent.KEYCODE_T to 20, KeyEvent.KEYCODE_Y to 21,
        KeyEvent.KEYCODE_U to 22, KeyEvent.KEYCODE_I to 23, KeyEvent.KEYCODE_O to 24,
        KeyEvent.KEYCODE_P to 25, KeyEvent.KEYCODE_LEFT_BRACKET to 26,
        KeyEvent.KEYCODE_RIGHT_BRACKET to 27, KeyEvent.KEYCODE_ENTER to KEY_ENTER,
        KeyEvent.KEYCODE_CTRL_LEFT to KEY_LEFTCTRL, KeyEvent.KEYCODE_A to 30,
        KeyEvent.KEYCODE_S to 31, KeyEvent.KEYCODE_D to 32, KeyEvent.KEYCODE_F to 33,
        KeyEvent.KEYCODE_G to 34, KeyEvent.KEYCODE_H to 35, KeyEvent.KEYCODE_J to 36,
        KeyEvent.KEYCODE_K to 37, KeyEvent.KEYCODE_L to 38, KeyEvent.KEYCODE_SEMICOLON to 39,
        KeyEvent.KEYCODE_APOSTROPHE to 40, KeyEvent.KEYCODE_GRAVE to 41,
        KeyEvent.KEYCODE_SHIFT_LEFT to KEY_LEFTSHIFT, KeyEvent.KEYCODE_BACKSLASH to 43,
        KeyEvent.KEYCODE_Z to 44, KeyEvent.KEYCODE_X to 45, KeyEvent.KEYCODE_C to 46,
        KeyEvent.KEYCODE_V to 47, KeyEvent.KEYCODE_B to 48, KeyEvent.KEYCODE_N to 49,
        KeyEvent.KEYCODE_M to 50, KeyEvent.KEYCODE_COMMA to 51, KeyEvent.KEYCODE_PERIOD to 52,
        KeyEvent.KEYCODE_SLASH to 53, KeyEvent.KEYCODE_SHIFT_RIGHT to 54,
        KeyEvent.KEYCODE_NUMPAD_MULTIPLY to 55, KeyEvent.KEYCODE_ALT_LEFT to KEY_LEFTALT,
        KeyEvent.KEYCODE_SPACE to KEY_SPACE, KeyEvent.KEYCODE_CAPS_LOCK to 58,
        KeyEvent.KEYCODE_F1 to 59, KeyEvent.KEYCODE_F2 to 60, KeyEvent.KEYCODE_F3 to 61,
        KeyEvent.KEYCODE_F4 to 62, KeyEvent.KEYCODE_F5 to 63, KeyEvent.KEYCODE_F6 to 64,
        KeyEvent.KEYCODE_F7 to 65, KeyEvent.KEYCODE_F8 to 66, KeyEvent.KEYCODE_F9 to 67,
        KeyEvent.KEYCODE_F10 to 68, KeyEvent.KEYCODE_NUM_LOCK to 69,
        KeyEvent.KEYCODE_SCROLL_LOCK to 70, KeyEvent.KEYCODE_F11 to 87, KeyEvent.KEYCODE_F12 to 88,
        KeyEvent.KEYCODE_NUMPAD_ENTER to 96, KeyEvent.KEYCODE_CTRL_RIGHT to 97,
        KeyEvent.KEYCODE_NUMPAD_DIVIDE to 98, KeyEvent.KEYCODE_SYSRQ to 99,
        KeyEvent.KEYCODE_ALT_RIGHT to 100, KeyEvent.KEYCODE_MOVE_HOME to KEY_HOME,
        KeyEvent.KEYCODE_DPAD_UP to KEY_UP, KeyEvent.KEYCODE_PAGE_UP to KEY_PAGEUP,
        KeyEvent.KEYCODE_DPAD_LEFT to KEY_LEFT, KeyEvent.KEYCODE_DPAD_RIGHT to KEY_RIGHT,
        KeyEvent.KEYCODE_MOVE_END to KEY_END, KeyEvent.KEYCODE_DPAD_DOWN to KEY_DOWN,
        KeyEvent.KEYCODE_PAGE_DOWN to KEY_PAGEDOWN, KeyEvent.KEYCODE_INSERT to 110,
        KeyEvent.KEYCODE_FORWARD_DEL to KEY_DELETE, KeyEvent.KEYCODE_BREAK to 119,
        KeyEvent.KEYCODE_META_LEFT to KEY_LEFTMETA, KeyEvent.KEYCODE_META_RIGHT to 126,
        KeyEvent.KEYCODE_MENU to 139,
    )
}

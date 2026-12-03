package com.github.rosetta.app

import android.content.Context
import androidx.core.content.edit
import com.github.rosetta.displaysys.DisplayInputBridge

/**
 * Persists user display & remote-control preferences and computes phone-friendly HiDPI defaults.
 */
internal class DisplayPreferences(context: Context) {
    enum class OrientationMode {
        AUTO,
        LANDSCAPE,
        PORTRAIT,
        ;

        fun next(): OrientationMode = when (this) {
            AUTO -> LANDSCAPE
            LANDSCAPE -> PORTRAIT
            PORTRAIT -> AUTO
        }
    }

    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    var scaleChoice: Float
        get() = prefs.getFloat(KEY_SCALE, SCALE_AUTO)
        set(value) = prefs.edit { putFloat(KEY_SCALE, value) }

    var touchMode: DisplayInputBridge.TouchMode
        get() = when (prefs.getString(KEY_TOUCH_MODE, null)) {
            DisplayInputBridge.TouchMode.TOUCH_POINTER.name ->
                DisplayInputBridge.TouchMode.TOUCH_POINTER

            DisplayInputBridge.TouchMode.MULTITOUCH.name ->
                DisplayInputBridge.TouchMode.MULTITOUCH

            else -> DisplayInputBridge.TouchMode.TOUCHPAD
        }
        set(value) = prefs.edit { putString(KEY_TOUCH_MODE, value.name) }

    var sensitivity: Float
        get() = prefs.getFloat(KEY_SENSITIVITY, 1.0f).coerceIn(MIN_SENSITIVITY, MAX_SENSITIVITY)
        set(value) = prefs.edit {
            putFloat(KEY_SENSITIVITY, value.coerceIn(MIN_SENSITIVITY, MAX_SENSITIVITY))
        }

    var naturalScroll: Boolean
        get() = prefs.getBoolean(KEY_NATURAL_SCROLL, true)
        set(value) = prefs.edit { putBoolean(KEY_NATURAL_SCROLL, value) }

    var showVirtualMouse: Boolean
        get() = prefs.getBoolean(KEY_VIRTUAL_MOUSE, false)
        set(value) = prefs.edit { putBoolean(KEY_VIRTUAL_MOUSE, value) }

    var autoShowKeyboard: Boolean
        get() = prefs.getBoolean(KEY_AUTO_KEYBOARD, false)
        set(value) = prefs.edit { putBoolean(KEY_AUTO_KEYBOARD, value) }

    var edgePeekHandle: Boolean
        get() = prefs.getBoolean(KEY_EDGE_PEEK, true)
        set(value) = prefs.edit { putBoolean(KEY_EDGE_PEEK, value) }

    var orientation: OrientationMode
        get() = when (prefs.getString(KEY_ORIENTATION, null)) {
            OrientationMode.LANDSCAPE.name -> OrientationMode.LANDSCAPE
            OrientationMode.PORTRAIT.name -> OrientationMode.PORTRAIT
            else -> OrientationMode.AUTO
        }
        set(value) = prefs.edit { putString(KEY_ORIENTATION, value.name) }

    var orbOnRight: Boolean
        get() = prefs.getBoolean(KEY_ORB_RIGHT, true)
        set(value) = prefs.edit { putBoolean(KEY_ORB_RIGHT, value) }

    var orbYFraction: Float
        get() = prefs.getFloat(KEY_ORB_Y, DEFAULT_ORB_Y).coerceIn(0f, 1f)
        set(value) = prefs.edit { putFloat(KEY_ORB_Y, value.coerceIn(0f, 1f)) }

    var mousePodXFraction: Float
        get() = prefs.getFloat(KEY_MOUSE_POD_X, DEFAULT_MOUSE_POD_X).coerceIn(0f, 1f)
        set(value) = prefs.edit { putFloat(KEY_MOUSE_POD_X, value.coerceIn(0f, 1f)) }

    var mousePodYFraction: Float
        get() = prefs.getFloat(KEY_MOUSE_POD_Y, DEFAULT_MOUSE_POD_Y).coerceIn(0f, 1f)
        set(value) = prefs.edit { putFloat(KEY_MOUSE_POD_Y, value.coerceIn(0f, 1f)) }

    fun resolvedScale(density: Float): Float {
        val chosen = scaleChoice
        return if (chosen > 0f) chosen else autoScaleForDensity(density)
    }

    companion object {
        const val SCALE_AUTO = 0f
        const val MIN_SENSITIVITY = 0.5f
        const val MAX_SENSITIVITY = 2.5f

        private const val PREFS_NAME = "rosetta_display_prefs"
        private const val KEY_SCALE = "scale_choice"
        private const val KEY_TOUCH_MODE = "touch_mode"
        private const val KEY_SENSITIVITY = "sensitivity"
        private const val KEY_NATURAL_SCROLL = "natural_scroll"
        private const val KEY_VIRTUAL_MOUSE = "show_virtual_mouse"
        private const val KEY_AUTO_KEYBOARD = "auto_show_keyboard"
        private const val KEY_EDGE_PEEK = "edge_peek_handle"
        private const val KEY_ORIENTATION = "orientation"
        private const val KEY_ORB_RIGHT = "orb_on_right"
        private const val KEY_ORB_Y = "orb_y_fraction"
        private const val KEY_MOUSE_POD_X = "mouse_pod_x_fraction"
        private const val KEY_MOUSE_POD_Y = "mouse_pod_y_fraction"
        private const val DEFAULT_ORB_Y = 0.38f
        private const val DEFAULT_MOUSE_POD_X = 0.05f
        private const val DEFAULT_MOUSE_POD_Y = 0.85f

        fun autoScaleForDensity(density: Float): Float = when {
            density >= 2.25f -> 2.0f
            density >= 1.5f -> 1.5f
            else -> 1.0f
        }
    }
}

package com.github.asl.rosetta.preferences

import androidx.compose.runtime.Immutable
import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.MutablePreferences
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.floatPreferencesKey
import androidx.datastore.preferences.core.stringPreferencesKey
import com.github.asl.rosetta.di.ProcessScope
import com.github.asl.sys.graphics.DisplayMetrics
import com.github.asl.sys.graphics.client.DisplayClient
import com.github.asl.sys.graphics.client.TabletMode
import com.github.asl.sys.graphics.client.TouchMode
import javax.inject.Inject
import javax.inject.Singleton
import kotlin.enums.enumEntries
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch

/**
 * Persists user display & remote-control preferences in Jetpack DataStore and computes
 * phone-friendly HiDPI defaults.
 */
@Singleton
class DisplayPreferences @Inject constructor(
    private val dataStore: DataStore<Preferences>,
    @ProcessScope private val processScope: CoroutineScope,
) {
    val snapshot: StateFlow<Snapshot?> = dataStore.data
        .map(::toSnapshot)
        .stateIn(processScope, SharingStarted.Eagerly, null)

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

    enum class BackKeyAction {
        ESC,
        ALT_LEFT,
        SUPER,
    }

    @Immutable
    data class Snapshot(
        val scaleChoice: Float = SCALE_AUTO,
        val touchMode: TouchMode = TouchMode.MULTITOUCH,
        val sensitivity: Float = 1.0f,
        val naturalScroll: Boolean = true,
        val showVirtualMouse: Boolean = false,
        val autoShowKeyboard: Boolean = true,
        val edgePeekHandle: Boolean = true,
        val multitouchLongPress: Boolean = false,
        val backKeyAction: BackKeyAction = BackKeyAction.ESC,
        val orientation: OrientationMode = OrientationMode.AUTO,
        val cutoutMode: DisplayClient.CutoutMode = DisplayClient.CutoutMode.AVOID,
        val orbOnRight: Boolean = true,
        val orbYFraction: Float = DEFAULT_ORB_Y,
        val mousePodXFraction: Float = DEFAULT_MOUSE_POD_X,
        val mousePodYFraction: Float = DEFAULT_MOUSE_POD_Y,
        val extDisplayAutoProject: Boolean = false,
        val extDisplayMode: DisplayClient.ExternalDisplayMode =
            DisplayClient.ExternalDisplayMode.AUTO,
        val extResolutionPreset: DisplayClient.ExternalResolutionPreset =
            DisplayClient.ExternalResolutionPreset.AUTO,
        val extOledDim: Boolean = false,
        val touchpadSensitivity: Float = 1.0f,
        val touchpadNaturalScroll: Boolean = true,
        val touchpadThreeFingerMiddleDrag: Boolean = false,
        val tabletMode: TabletMode = TabletMode.HYBRID,
        val tabletForceProportions: Boolean = true,
        val tabletAreaScale: Float = 1.0f,
        val tabletLeftHanded: Boolean = false,
        val expressKeysOnLeft: Boolean = false,
    ) {
        fun resolvedScale(density: Float): Float =
            if (scaleChoice > 0f) scaleChoice else autoScaleForDensity(density)
    }

    suspend fun load(): Snapshot = snapshot.filterNotNull().first()

    fun setScaleChoice(value: Float) = update { it[KEY_SCALE] = value }

    fun setTouchMode(value: TouchMode) = update { it[KEY_TOUCH_MODE] = value.name }

    fun setSensitivity(value: Float) = update {
        it[KEY_SENSITIVITY] = value.coerceIn(MIN_SENSITIVITY, MAX_SENSITIVITY)
    }

    fun setNaturalScroll(value: Boolean) = update { it[KEY_NATURAL_SCROLL] = value }

    fun setShowVirtualMouse(value: Boolean) = update { it[KEY_VIRTUAL_MOUSE] = value }

    fun setAutoShowKeyboard(value: Boolean) = update { it[KEY_AUTO_KEYBOARD] = value }

    fun setEdgePeekHandle(value: Boolean) = update { it[KEY_EDGE_PEEK] = value }

    fun setMultitouchLongPress(value: Boolean) = update { it[KEY_MT_LONG_PRESS] = value }

    fun setBackKeyAction(value: BackKeyAction) = update { it[KEY_BACK_ACTION] = value.name }

    fun setOrientation(value: OrientationMode) = update { it[KEY_ORIENTATION] = value.name }

    fun setCutoutMode(value: DisplayClient.CutoutMode) = update { it[KEY_CUTOUT] = value.name }

    fun setOrbPosition(onRight: Boolean, yFraction: Float) = update {
        it[KEY_ORB_RIGHT] = onRight
        it[KEY_ORB_Y] = yFraction.coerceIn(0f, 1f)
    }

    fun setMousePodPosition(xFraction: Float, yFraction: Float) = update {
        it[KEY_MOUSE_POD_X] = xFraction.coerceIn(0f, 1f)
        it[KEY_MOUSE_POD_Y] = yFraction.coerceIn(0f, 1f)
    }

    fun setExtDisplayAutoProject(value: Boolean) = update { it[KEY_EXT_AUTO_PROJECT] = value }

    fun setExtDisplayMode(value: DisplayClient.ExternalDisplayMode) =
        update { it[KEY_EXT_DISPLAY_MODE] = value.name }

    fun setExtResolutionPreset(value: DisplayClient.ExternalResolutionPreset) =
        update { it[KEY_EXT_RESOLUTION_PRESET] = value.name }

    fun setExtOledDim(value: Boolean) = update { it[KEY_EXT_OLED_DIM] = value }

    fun setTouchpadSensitivity(value: Float) = update {
        it[KEY_TOUCHPAD_SENSITIVITY] = value.coerceIn(MIN_SENSITIVITY, MAX_SENSITIVITY)
    }

    fun setTouchpadNaturalScroll(value: Boolean) = update {
        it[KEY_TOUCHPAD_NATURAL_SCROLL] = value
    }

    fun setTouchpadThreeFingerMiddleDrag(value: Boolean) =
        update { it[KEY_TOUCHPAD_THREE_FINGER_DRAG] = value }

    fun setTabletMode(value: TabletMode) = update { it[KEY_TABLET_MODE] = value.name }

    fun setTabletForceProportions(value: Boolean) =
        update { it[KEY_TABLET_FORCE_PROPORTIONS] = value }

    fun setTabletAreaScale(value: Float) = update {
        it[KEY_TABLET_AREA_SCALE] = value.coerceIn(MIN_TABLET_SCALE, MAX_TABLET_SCALE)
    }

    fun setTabletLeftHanded(value: Boolean) = update { it[KEY_TABLET_LEFT_HANDED] = value }

    fun setExpressKeysOnLeft(value: Boolean) = update { it[KEY_EXPRESS_KEYS_ON_LEFT] = value }

    private fun update(block: (MutablePreferences) -> Unit) {
        processScope.launch(Dispatchers.IO) {
            dataStore.edit(block)
        }
    }

    private fun toSnapshot(prefs: Preferences): Snapshot = Snapshot(
        scaleChoice = prefs[KEY_SCALE] ?: SCALE_AUTO,
        touchMode = prefs.enumOrDefault(KEY_TOUCH_MODE, TouchMode.MULTITOUCH),
        sensitivity = (prefs[KEY_SENSITIVITY] ?: 1.0f).coerceIn(MIN_SENSITIVITY, MAX_SENSITIVITY),
        naturalScroll = prefs[KEY_NATURAL_SCROLL] ?: true,
        showVirtualMouse = prefs[KEY_VIRTUAL_MOUSE] ?: false,
        autoShowKeyboard = prefs[KEY_AUTO_KEYBOARD] ?: true,
        edgePeekHandle = prefs[KEY_EDGE_PEEK] ?: true,
        multitouchLongPress = prefs[KEY_MT_LONG_PRESS] ?: false,
        backKeyAction = prefs.enumOrDefault(KEY_BACK_ACTION, BackKeyAction.ESC),
        orientation = prefs.enumOrDefault(KEY_ORIENTATION, OrientationMode.AUTO),
        cutoutMode = prefs.enumOrDefault(KEY_CUTOUT, DisplayClient.CutoutMode.AVOID),
        orbOnRight = prefs[KEY_ORB_RIGHT] ?: true,
        orbYFraction = (prefs[KEY_ORB_Y] ?: DEFAULT_ORB_Y).coerceIn(0f, 1f),
        mousePodXFraction = (prefs[KEY_MOUSE_POD_X] ?: DEFAULT_MOUSE_POD_X).coerceIn(0f, 1f),
        mousePodYFraction = (prefs[KEY_MOUSE_POD_Y] ?: DEFAULT_MOUSE_POD_Y).coerceIn(0f, 1f),
        extDisplayAutoProject = prefs[KEY_EXT_AUTO_PROJECT] ?: false,
        extDisplayMode = prefs.enumOrDefault(
            KEY_EXT_DISPLAY_MODE,
            DisplayClient.ExternalDisplayMode.AUTO,
        ),
        extResolutionPreset = prefs.enumOrDefault(
            KEY_EXT_RESOLUTION_PRESET,
            DisplayClient.ExternalResolutionPreset.AUTO,
        ),
        extOledDim = prefs[KEY_EXT_OLED_DIM] ?: false,
        touchpadSensitivity = (prefs[KEY_TOUCHPAD_SENSITIVITY] ?: 1.0f)
            .coerceIn(MIN_SENSITIVITY, MAX_SENSITIVITY),
        touchpadNaturalScroll = prefs[KEY_TOUCHPAD_NATURAL_SCROLL] ?: true,
        touchpadThreeFingerMiddleDrag = prefs[KEY_TOUCHPAD_THREE_FINGER_DRAG] ?: false,
        tabletMode = prefs.enumOrDefault(KEY_TABLET_MODE, TabletMode.HYBRID),
        tabletForceProportions = prefs[KEY_TABLET_FORCE_PROPORTIONS] ?: true,
        tabletAreaScale = (prefs[KEY_TABLET_AREA_SCALE] ?: MAX_TABLET_SCALE)
            .coerceIn(MIN_TABLET_SCALE, MAX_TABLET_SCALE),
        tabletLeftHanded = prefs[KEY_TABLET_LEFT_HANDED] ?: false,
        expressKeysOnLeft = prefs[KEY_EXPRESS_KEYS_ON_LEFT] ?: false,
    )

    private inline fun <reified T : Enum<T>> Preferences.enumOrDefault(
        key: Preferences.Key<String>,
        default: T,
    ): T {
        val stored = this[key] ?: return default
        return enumEntries<T>().firstOrNull { it.name == stored } ?: default
    }

    companion object {
        const val SCALE_AUTO = 0f
        const val MIN_SENSITIVITY = 0.5f
        const val MAX_SENSITIVITY = 2.5f
        const val MIN_TABLET_SCALE = 0.5f
        const val MAX_TABLET_SCALE = 1.0f

        private val KEY_SCALE = floatPreferencesKey("display_scale_choice")
        private val KEY_TOUCH_MODE = stringPreferencesKey("display_touch_mode")
        private val KEY_SENSITIVITY = floatPreferencesKey("display_sensitivity")
        private val KEY_NATURAL_SCROLL = booleanPreferencesKey("display_natural_scroll")
        private val KEY_VIRTUAL_MOUSE = booleanPreferencesKey("display_show_virtual_mouse")
        private val KEY_AUTO_KEYBOARD = booleanPreferencesKey("display_auto_show_keyboard")
        private val KEY_EDGE_PEEK = booleanPreferencesKey("display_edge_peek_handle")
        private val KEY_MT_LONG_PRESS = booleanPreferencesKey("display_mt_long_press")
        private val KEY_BACK_ACTION = stringPreferencesKey("display_back_key_action")
        private val KEY_ORIENTATION = stringPreferencesKey("display_orientation")
        private val KEY_CUTOUT = stringPreferencesKey("display_cutout_mode")
        private val KEY_ORB_RIGHT = booleanPreferencesKey("display_orb_on_right")
        private val KEY_ORB_Y = floatPreferencesKey("display_orb_y_fraction")
        private val KEY_MOUSE_POD_X = floatPreferencesKey("display_mouse_pod_x_fraction")
        private val KEY_MOUSE_POD_Y = floatPreferencesKey("display_mouse_pod_y_fraction")
        private val KEY_EXT_AUTO_PROJECT = booleanPreferencesKey("ext_display_auto_project")
        private val KEY_EXT_DISPLAY_MODE = stringPreferencesKey("ext_display_mode")
        private val KEY_EXT_RESOLUTION_PRESET = stringPreferencesKey("ext_resolution_preset")
        private val KEY_EXT_OLED_DIM = booleanPreferencesKey("ext_oled_dim")
        private val KEY_TOUCHPAD_SENSITIVITY = floatPreferencesKey("touchpad_sensitivity")
        private val KEY_TOUCHPAD_NATURAL_SCROLL = booleanPreferencesKey("touchpad_natural_scroll")
        private val KEY_TOUCHPAD_THREE_FINGER_DRAG =
            booleanPreferencesKey("touchpad_three_finger_middle_drag")
        private val KEY_TABLET_MODE = stringPreferencesKey("tablet_mode")
        private val KEY_TABLET_FORCE_PROPORTIONS = booleanPreferencesKey("tablet_force_proportions")
        private val KEY_TABLET_AREA_SCALE = floatPreferencesKey("tablet_area_scale")
        private val KEY_TABLET_LEFT_HANDED = booleanPreferencesKey("tablet_left_handed")
        private val KEY_EXPRESS_KEYS_ON_LEFT = booleanPreferencesKey("express_keys_on_left")
        private const val DEFAULT_ORB_Y = 0.38f
        private const val DEFAULT_MOUSE_POD_X = 0.05f
        private const val DEFAULT_MOUSE_POD_Y = 0.85f

        fun autoScaleForDensity(density: Float): Float = DisplayMetrics.defaultHiDpiScale(density)
    }
}

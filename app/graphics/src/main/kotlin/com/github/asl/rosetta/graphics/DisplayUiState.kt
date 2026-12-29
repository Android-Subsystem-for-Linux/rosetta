package com.github.asl.rosetta.graphics

import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.Stable
import androidx.compose.ui.res.stringResource
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.sys.graphics.client.DisplayClient
import com.github.asl.sys.graphics.client.StylusIndicator
import com.github.asl.sys.graphics.client.StylusTool
import com.github.asl.sys.graphics.client.TabletActiveArea
import com.github.asl.sys.graphics.client.TabletMode
import com.github.asl.sys.graphics.client.TouchMode
import com.github.asl.sys.graphics.client.TouchVisual
import java.util.Locale
import kotlin.math.roundToInt

/** Unidirectional UI state and action contract for [DisplayController]'s Compose remote overlay. */
@Immutable
internal data class DisplayUiState(
    val containerName: String = "",
    val client: DisplayClient.State = DisplayClient.State(),
    val externalDisplay: DisplayClient.ExternalDisplaySnapshot =
        DisplayClient.ExternalDisplaySnapshot(),
    val tabletActiveArea: TabletActiveArea = EMPTY_TABLET_AREA,
    val stylusIndicator: StylusIndicator = EMPTY_STYLUS_INDICATOR,
    val oledDimAwake: Boolean = false,
    val activePanel: ActivePanel = ActivePanel.NONE,
    val prefs: DisplayPreferences.Snapshot = DisplayPreferences.Snapshot(),
    val displayDensity: Float = 2.0f,
    val toast: ToastMessage? = null,
) {
    enum class ActivePanel { NONE, QUICK_BAR, HUB, SHORTCUTS, SETTINGS }

    @Immutable
    data class ToastMessage(val id: Long, val text: String)

    @Immutable
    data class TouchVisualEvent(val id: Long, val kind: TouchVisual, val x: Float, val y: Float)

    @Stable
    interface Actions {
        fun onOpenPanel(panel: ActivePanel)

        fun onSelectTouchMode(mode: TouchMode)

        fun onToggleKeyboard()

        fun onHideKeyboard()

        fun onToggleOneShotRightClick()

        fun onCancelOneShotRightClick()

        fun onToggleVirtualMouse()

        fun onSetVirtualMouse(enabled: Boolean)

        fun onCycleOrientation()

        fun onSelectOrientation(mode: DisplayPreferences.OrientationMode)

        fun onSelectCutoutMode(mode: DisplayClient.CutoutMode)

        fun onToggleQuickZoom()

        fun onSetZoom(zoom: Float)

        fun onResetZoom()

        fun onToggleDragLock()

        fun onReleaseDragLock()

        fun onPasteClipboard()

        fun onSelectScale(scaleChoice: Float)

        fun onSetSensitivity(sensitivity: Float)

        fun onSetNaturalScroll(enabled: Boolean)

        fun onSetAutoShowKeyboard(enabled: Boolean)

        fun onSetEdgePeekHandle(enabled: Boolean)

        fun onSetMultitouchLongPress(enabled: Boolean)

        fun onSelectBackKeyAction(action: DisplayPreferences.BackKeyAction)

        fun onStartExternalProjection()

        fun onStopExternalProjection()

        fun onDismissExternalBanner()

        fun onSelectExternalDisplayMode(mode: DisplayClient.ExternalDisplayMode)

        fun onSetExtDisplayAutoProject(enabled: Boolean)

        fun onSelectExternalResolutionPreset(preset: DisplayClient.ExternalResolutionPreset)

        fun onSetExtOledDim(enabled: Boolean)

        fun onToggleOledDim()

        fun onWakeOledDim()

        fun onTogglePointerCapture()

        fun onToggleExpressMmb()

        fun onSetTouchpadSensitivity(sensitivity: Float)

        fun onSetTouchpadNaturalScroll(enabled: Boolean)

        fun onSetTouchpadThreeFingerMiddleDrag(enabled: Boolean)

        fun onSelectTabletMode(mode: TabletMode)

        fun onSetTabletForceProportions(enabled: Boolean)

        fun onSelectTabletAreaScale(scale: Float)

        fun onSetTabletLeftHanded(enabled: Boolean)

        fun onSelectExpressKeysOnLeft(onLeft: Boolean)

        fun onMouseButton(evdevButton: Int, pressed: Boolean)

        fun onVirtualScroll(deltaVHiRes: Int)

        fun onSendKeyTap(evdevCode: Int)

        fun onToggleStickyModifier(evdevCode: Int)

        fun onSendCombo(vararg evdevCodes: Int)

        fun onOrbPositionChanged(onRight: Boolean, yFraction: Float)

        fun onMousePodPositionChanged(xFraction: Float, yFraction: Float)

        fun onRetryConnect()

        fun onExit()
    }

    val resolvedScale: Float
        get() = prefs.resolvedScale(displayDensity)

    val isOledDimActive: Boolean
        get() = client.isProjectingExternal &&
            prefs.extOledDim &&
            !oledDimAwake &&
            activePanel == ActivePanel.NONE &&
            !client.keyboardOpen &&
            !client.imeVisible

    @Composable
    fun logicalStatusText(): String {
        val ds = client.display
        val scale = if (client.isProjectingExternal) {
            if (prefs.extResolutionPreset == DisplayClient.ExternalResolutionPreset.NATIVE_2X) {
                2.0f
            } else {
                1.0f
            }
        } else {
            resolvedScale
        }
        val hz = if (ds.refreshMhz > 0) ds.refreshMhz / 1000 else 60
        val logicalW = (ds.width / scale.coerceAtLeast(1f)).roundToInt()
        val logicalH = (ds.height / scale.coerceAtLeast(1f)).roundToInt()
        return if (logicalW > 0 && logicalH > 0) {
            val scaleStr = String.format(Locale.US, "%.1f×", scale)
            stringResource(R.string.display_status_logical, logicalW, logicalH, scaleStr, hz)
        } else {
            stringResource(R.string.display_status_hz, hz)
        }
    }

    companion object {
        val EMPTY_TABLET_AREA = TabletActiveArea(
            active = false,
            leftPx = 0f,
            topPx = 0f,
            rightPx = 0f,
            bottomPx = 0f,
            widthMm = 0,
            heightMm = 0,
            forceProportions = true,
            areaScale = 1.0f,
            leftHanded = false,
        )

        val EMPTY_STYLUS_INDICATOR = StylusIndicator(
            inProximity = false,
            touching = false,
            tool = StylusTool.PEN,
            xPx = 0f,
            yPx = 0f,
            pressure = 0f,
        )

        fun touchModeLabelRes(mode: TouchMode): Int = when (mode) {
            TouchMode.TOUCHPAD -> R.string.display_mode_pad
            TouchMode.TOUCH_POINTER -> R.string.display_mode_pointer
            TouchMode.MULTITOUCH -> R.string.display_mode_multitouch
        }

        fun orientationLabelRes(mode: DisplayPreferences.OrientationMode): Int = when (mode) {
            DisplayPreferences.OrientationMode.AUTO -> R.string.display_auto
            DisplayPreferences.OrientationMode.LANDSCAPE -> R.string.display_orient_land
            DisplayPreferences.OrientationMode.PORTRAIT -> R.string.display_orient_port
        }

        fun externalModeLabelRes(mode: DisplayClient.ExternalDisplayMode): Int = when (mode) {
            DisplayClient.ExternalDisplayMode.AUTO -> R.string.display_ext_mode_auto

            DisplayClient.ExternalDisplayMode.FORCE_PRESENTATION ->
                R.string.display_ext_mode_force

            DisplayClient.ExternalDisplayMode.NATIVE_DESKTOP -> R.string.display_ext_mode_native
        }

        fun resolutionPresetLabelRes(preset: DisplayClient.ExternalResolutionPreset): Int =
            when (preset) {
                DisplayClient.ExternalResolutionPreset.AUTO -> R.string.display_ext_preset_auto

                DisplayClient.ExternalResolutionPreset.FIT_1080P ->
                    R.string.display_ext_preset_1080p

                DisplayClient.ExternalResolutionPreset.FIT_1440P ->
                    R.string.display_ext_preset_1440p

                DisplayClient.ExternalResolutionPreset.FIT_720P ->
                    R.string.display_ext_preset_720p

                DisplayClient.ExternalResolutionPreset.NATIVE_1X ->
                    R.string.display_ext_preset_native_1x

                DisplayClient.ExternalResolutionPreset.NATIVE_2X ->
                    R.string.display_ext_preset_native_2x
            }

        fun tabletModeLabelRes(mode: TabletMode): Int = when (mode) {
            TabletMode.HYBRID -> R.string.display_tablet_mode_hybrid
            TabletMode.PEN_ONLY -> R.string.display_tablet_mode_pen_only
            TabletMode.OFF -> R.string.display_tablet_mode_off
        }
    }
}

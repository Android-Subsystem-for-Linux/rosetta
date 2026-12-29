package com.github.asl.rosetta.graphics

import android.content.pm.ActivityInfo
import android.view.WindowManager
import androidx.lifecycle.Lifecycle
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.sys.graphics.client.DisplayActivity
import com.github.asl.sys.graphics.client.DisplayClient
import com.github.asl.sys.graphics.client.TabletConfig
import com.github.asl.sys.graphics.client.TouchpadConfig
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Coordinates external-display preferences, companion orientation unlocking, OLED dim brightness
 * and wake timeout, Pointer Capture requests, and touchpad/tablet profile synchronization for
 * [DisplayController].
 */
internal class DisplayExternalController(
    private val activity: DisplayActivity,
    private val scope: CoroutineScope,
    private val client: DisplayClient,
    private val prefs: DisplayPreferences,
    private val readState: () -> DisplayUiState,
    private val updateState: ((DisplayUiState) -> DisplayUiState) -> Unit,
    private val showToast: (String) -> Unit,
) {
    private var oledWakeJob: Job? = null

    fun applyPreferences(prev: DisplayPreferences.Snapshot?, next: DisplayPreferences.Snapshot) {
        if (prev == null || prev.extDisplayMode != next.extDisplayMode) {
            client.externalDisplayMode = next.extDisplayMode
        }
        if (prev == null || prev.extDisplayAutoProject != next.extDisplayAutoProject) {
            client.externalAutoProject = next.extDisplayAutoProject
        }
        if (prev == null || prev.extResolutionPreset != next.extResolutionPreset) {
            client.externalResolutionPreset = next.extResolutionPreset
        }
        if (prev == null ||
            prev.sensitivity != next.sensitivity ||
            prev.naturalScroll != next.naturalScroll ||
            prev.touchpadSensitivity != next.touchpadSensitivity ||
            prev.touchpadNaturalScroll != next.touchpadNaturalScroll ||
            prev.touchpadThreeFingerMiddleDrag != next.touchpadThreeFingerMiddleDrag
        ) {
            syncTouchpadConfig(next, readState().client.isProjectingExternal)
        }
        if (prev == null ||
            prev.tabletMode != next.tabletMode ||
            prev.tabletForceProportions != next.tabletForceProportions ||
            prev.tabletAreaScale != next.tabletAreaScale ||
            prev.tabletLeftHanded != next.tabletLeftHanded
        ) {
            client.input.setTabletConfig(
                TabletConfig(
                    mode = next.tabletMode,
                    forceProportions = next.tabletForceProportions,
                    areaScale = next.tabletAreaScale,
                    leftHanded = next.tabletLeftHanded,
                ),
            )
        }
        if (prev == null || prev.extOledDim != next.extOledDim) {
            if (!next.extOledDim) cancelWakeTimer()
            reconcileBrightness()
        }
    }

    fun onProjectionChanged(projecting: Boolean) {
        if (!projecting) {
            cancelWakeTimer()
        }
        reconcileOrientation()
        syncTouchpadConfig(readState().prefs, projecting)
        reconcileBrightness()
    }

    fun startProjection() {
        updateState { it.copy(activePanel = DisplayUiState.ActivePanel.NONE) }
        if (!client.startExternalProjection()) {
            showToast(activity.getString(R.string.display_ext_start_failed))
        }
    }

    fun stopProjection() {
        cancelWakeTimer()
        updateState {
            it.copy(
                activePanel = DisplayUiState.ActivePanel.NONE,
                oledDimAwake = false,
            )
        }
        client.stopExternalProjection()
    }

    fun setOledDim(enabled: Boolean) {
        cancelWakeTimer()
        updateState { it.copy(oledDimAwake = false) }
        prefs.setExtOledDim(enabled)
    }

    fun wakeOledDim() {
        val state = readState()
        if (!state.client.isProjectingExternal || !state.prefs.extOledDim) return
        updateState { it.copy(oledDimAwake = true) }
        reconcileBrightness()
        cancelWakeTimer()
        oledWakeJob = scope.launch {
            delay(OLED_DIM_WAKE_TIMEOUT)
            updateState { it.copy(oledDimAwake = false) }
            reconcileBrightness()
        }
    }

    fun togglePointerCapture() {
        if (readState().client.pointerCaptured) {
            client.releasePointerCapture()
            return
        }
        client.requestPointerCapture(
            onTimeoutFallback = {
                showToast(activity.getString(R.string.display_pointer_capture_unavailable))
            },
        )
    }

    fun reconcileOrientation() {
        val state = readState()
        val effective = if (state.client.isProjectingExternal) {
            DisplayPreferences.OrientationMode.AUTO
        } else {
            state.prefs.orientation
        }
        applyOrientation(effective)
    }

    fun applyOrientation(mode: DisplayPreferences.OrientationMode) {
        activity.requestedOrientation = when (mode) {
            DisplayPreferences.OrientationMode.AUTO -> ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED

            DisplayPreferences.OrientationMode.LANDSCAPE ->
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE

            DisplayPreferences.OrientationMode.PORTRAIT ->
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
        }
    }

    fun reconcileBrightness() {
        val resumed = activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)
        val brightness = if (resumed && readState().isOledDimActive) {
            MIN_OLED_BRIGHTNESS
        } else {
            WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE
        }
        client.setPhoneScreenBrightness(brightness)
    }

    fun onPause() {
        cancelWakeTimer()
        updateState { it.copy(oledDimAwake = false) }
        client.setPhoneScreenBrightness(WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE)
    }

    fun cancelWakeTimer() {
        oledWakeJob?.cancel()
        oledWakeJob = null
    }

    private fun syncTouchpadConfig(
        snapshot: DisplayPreferences.Snapshot,
        projectingExternal: Boolean,
    ) {
        val config = if (projectingExternal) {
            TouchpadConfig(
                sensitivity = snapshot.touchpadSensitivity,
                naturalScroll = snapshot.touchpadNaturalScroll,
                threeFingerMiddleDrag = snapshot.touchpadThreeFingerMiddleDrag,
            )
        } else {
            TouchpadConfig(
                sensitivity = snapshot.sensitivity,
                naturalScroll = snapshot.naturalScroll,
                threeFingerMiddleDrag = snapshot.touchpadThreeFingerMiddleDrag,
            )
        }
        client.input.setTouchpadConfig(config)
    }

    private companion object {
        const val MIN_OLED_BRIGHTNESS = 0.01f
        val OLED_DIM_WAKE_TIMEOUT = 4.seconds
    }
}

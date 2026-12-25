package com.github.asl.rosetta.graphics

import android.content.pm.ActivityInfo
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.sys.graphics.client.DisplayActivity
import com.github.asl.sys.graphics.client.DisplayClient
import com.github.asl.sys.graphics.client.DisplayClient.Companion.scroll
import com.github.asl.sys.graphics.client.DisplayClient.Companion.sendKeyCombo
import com.github.asl.sys.graphics.client.TouchMode
import java.util.concurrent.atomic.AtomicLong
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.job
import kotlinx.coroutines.launch

/**
 * Rosetta HUD, preferences, transition reveal, and back-navigation controller backed by
 * [DisplayClient].
 */
internal class DisplayController(
    private val activity: DisplayActivity,
    private val bars: WindowSystemBars,
    private val prefs: DisplayPreferences,
    private val target: MainViewModel.DisplayTarget,
    private val onReadyToReveal: () -> Unit,
    private val onRequestExit: () -> Unit,
) : DefaultLifecycleObserver {
    private val scope = activity.lifecycleScope.coroutineContext.let {
        CoroutineScope(it + SupervisorJob(it.job))
    }
    private var uiState by mutableStateOf(
        DisplayUiState(
            containerName = target.name,
            prefs = prefs.snapshot.value ?: DisplayPreferences.Snapshot(),
            displayDensity = activity.resources.displayMetrics.density,
        ),
    )
    private val client = DisplayClient(
        activity = activity,
        containerId = target.containerId,
        initialScale = uiState.resolvedScale,
        initialCutoutMode = uiState.prefs.cutoutMode,
    )
    private val actions = createActions()
    private val zoomState = mutableFloatStateOf(1.0f)
    private val touchVisualState = mutableStateOf<DisplayUiState.TouchVisualEvent?>(null)

    private var focusHandle: AutoCloseable? = null
    private var appliedPrefs: DisplayPreferences.Snapshot? = null
    private var toastJob: Job? = null
    private var idleRevealJob: Job? = null
    private var firstFrameTimeoutJob: Job? = null
    private var revealed = false
    private var showedBackHint = false

    fun start() {
        activity.lifecycle.addObserver(this)
        focusHandle = activity.addOnWindowFocusChangedListener { hasFocus ->
            if (hasFocus && revealed) bars.enterImmersive()
        }
        observeClient()
        scope.launch {
            val loaded = prefs.snapshot.value ?: prefs.load()
            applyPreferences(loaded)
            client.start()
            prefs.snapshot.filterNotNull().collect(::applyPreferences)
        }
    }

    @Composable
    fun Content(suppressHud: Boolean, transitionCovering: Boolean) {
        DisplayScreen.Content(
            dark = target.dark,
            oled = target.oled,
            state = uiState,
            zoomState = zoomState,
            touchVisualState = touchVisualState,
            suppressHud = suppressHud,
            transitionCovering = transitionCovering,
            onImeViewportChanged = client.input::updateImeViewport,
            onImeOcclusionChanged = client::setImeOcclusion,
            actions = actions,
        )
    }

    override fun onResume(owner: LifecycleOwner) {
        if (revealed) bars.enterImmersive()
    }

    fun applyImmersiveBars() = bars.enterImmersive()

    fun prepareExit() = client.prepareExit()

    fun close() {
        activity.lifecycle.removeObserver(this)
        focusHandle?.close()
        focusHandle = null
        client.close()
        scope.coroutineContext.job.cancel()
        applyOrientation(DisplayPreferences.OrientationMode.AUTO)
    }

    fun handleBackNavigation() {
        if (uiState.activePanel != DisplayUiState.ActivePanel.NONE) {
            uiState = uiState.copy(activePanel = DisplayUiState.ActivePanel.NONE)
            return
        }
        val cs = uiState.client
        if (cs.keyboardOpen || cs.imeVisible) {
            client.setSoftKeyboardOpen(false)
            return
        }
        if (!revealed || !cs.isConnectedAndReady || !cs.display.kmsActive) {
            requestExit()
            return
        }
        val keyLabelRes = when (uiState.prefs.backKeyAction) {
            DisplayPreferences.BackKeyAction.ESC -> {
                client.input.tapKey(EvdevKeys.KEY_ESC)
                R.string.display_back_action_esc
            }

            DisplayPreferences.BackKeyAction.ALT_LEFT -> {
                client.input.sendKeyCombo(EvdevKeys.KEY_LEFTALT, EvdevKeys.KEY_LEFT)
                R.string.display_back_action_alt_left
            }

            DisplayPreferences.BackKeyAction.SUPER -> {
                client.input.tapKey(EvdevKeys.KEY_LEFTMETA)
                R.string.display_shortcut_overview
            }
        }
        if (!showedBackHint) {
            showedBackHint = true
            val keyLabel = activity.getString(keyLabelRes)
            showToast(activity.getString(R.string.display_back_sent_hint, keyLabel))
        }
    }

    private fun observeClient() {
        scope.launch {
            client.state.collect { next ->
                uiState = uiState.copy(client = next)
                updateRevealProgress(next)
            }
        }
        scope.launch {
            client.zoom.collect { zoomState.floatValue = it }
        }
        scope.launch {
            client.touchVisuals.collect { event ->
                val id = visualSeq.incrementAndGet()
                touchVisualState.value =
                    DisplayUiState.TouchVisualEvent(id, event.kind, event.x, event.y)
            }
        }
    }

    private fun updateRevealProgress(next: DisplayClient.State) {
        if (revealed) return
        val ds = next.display
        if (next.unavailable || ds.firstFramePresented) {
            triggerRevealOnce()
        } else if (ds.ready && ds.surfaceAttached) {
            if (!ds.kmsActive) {
                if (idleRevealJob == null) {
                    idleRevealJob = scope.launch {
                        delay(IDLE_REVEAL_GRACE)
                        triggerRevealOnce()
                    }
                }
            } else if (firstFrameTimeoutJob == null) {
                firstFrameTimeoutJob = scope.launch {
                    delay(FIRST_FRAME_REVEAL_TIMEOUT)
                    triggerRevealOnce()
                }
            }
        }
    }

    private fun applyPreferences(next: DisplayPreferences.Snapshot) {
        val prev = appliedPrefs
        if (prev == next) return
        appliedPrefs = next
        uiState = uiState.copy(prefs = next)
        if (prev == null || prev.orientation != next.orientation) {
            applyOrientation(next.orientation)
        }
        if (prev == null || prev.cutoutMode != next.cutoutMode) {
            client.cutoutMode = next.cutoutMode
        }
        if (prev == null || prev.touchMode != next.touchMode) {
            client.input.setTouchMode(next.touchMode)
        }
        if (prev == null || prev.sensitivity != next.sensitivity) {
            client.input.setSensitivity(next.sensitivity)
        }
        if (prev == null || prev.naturalScroll != next.naturalScroll) {
            client.input.setNaturalScroll(next.naturalScroll)
        }
        if (prev == null || prev.multitouchLongPress != next.multitouchLongPress) {
            client.input.setMultitouchLongPress(next.multitouchLongPress)
        }
        if (prev == null || prev.autoShowKeyboard != next.autoShowKeyboard) {
            client.autoShowKeyboard = next.autoShowKeyboard
        }
        if (prev == null || prev.scaleChoice != next.scaleChoice) {
            client.updateScale(uiState.resolvedScale)
        }
    }

    private fun requestExit() {
        prepareExit()
        onRequestExit()
    }

    private fun triggerRevealOnce() {
        if (revealed) return
        revealed = true
        idleRevealJob?.cancel()
        idleRevealJob = null
        firstFrameTimeoutJob?.cancel()
        firstFrameTimeoutJob = null
        onReadyToReveal()
    }

    private fun applyOrientation(mode: DisplayPreferences.OrientationMode) {
        activity.requestedOrientation = when (mode) {
            DisplayPreferences.OrientationMode.AUTO -> ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED

            DisplayPreferences.OrientationMode.LANDSCAPE ->
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE

            DisplayPreferences.OrientationMode.PORTRAIT ->
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
        }
    }

    private fun showToast(text: String) {
        val id = toastSeq.incrementAndGet()
        uiState = uiState.copy(toast = DisplayUiState.ToastMessage(id, text))
        toastJob?.cancel()
        toastJob = scope.launch {
            delay(TOAST_DURATION)
            if (uiState.toast?.id == id) uiState = uiState.copy(toast = null)
        }
    }

    private fun createActions() = object : DisplayUiState.Actions {
        override fun onOpenPanel(panel: DisplayUiState.ActivePanel) {
            uiState = uiState.copy(activePanel = panel)
        }

        override fun onSelectTouchMode(mode: TouchMode) {
            if (uiState.prefs.touchMode == mode) return
            prefs.setTouchMode(mode)
            val (nameRes, descRes) = when (mode) {
                TouchMode.TOUCHPAD ->
                    R.string.display_mode_pad to R.string.display_mode_pad_desc

                TouchMode.TOUCH_POINTER ->
                    R.string.display_mode_pointer to R.string.display_mode_pointer_desc

                TouchMode.MULTITOUCH ->
                    R.string.display_mode_multitouch to R.string.display_mode_multitouch_desc
            }
            showToast(
                activity.getString(
                    R.string.display_mode_switched,
                    activity.getString(nameRes),
                    activity.getString(descRes),
                ),
            )
        }

        override fun onToggleKeyboard() = client.setSoftKeyboardOpen(!uiState.client.keyboardOpen)

        override fun onHideKeyboard() = client.setSoftKeyboardOpen(false)

        override fun onToggleOneShotRightClick() {
            client.input.setOneShotRightClick(!uiState.client.oneShotRightClick)
        }

        override fun onCancelOneShotRightClick() = client.input.setOneShotRightClick(false)

        override fun onToggleVirtualMouse() = onSetVirtualMouse(!uiState.prefs.showVirtualMouse)

        override fun onSetVirtualMouse(enabled: Boolean) = prefs.setShowVirtualMouse(enabled)

        override fun onCycleOrientation() = onSelectOrientation(uiState.prefs.orientation.next())

        override fun onSelectOrientation(mode: DisplayPreferences.OrientationMode) =
            prefs.setOrientation(mode)

        override fun onSelectCutoutMode(mode: DisplayClient.CutoutMode) = prefs.setCutoutMode(mode)

        override fun onToggleQuickZoom() = if (client.zoom.value > 1.02f) {
            client.input.resetViewport()
        } else {
            client.input.setViewportZoom(QUICK_ZOOM_LEVEL)
        }

        override fun onSetZoom(zoom: Float) = client.input.setViewportZoom(zoom)

        override fun onResetZoom() = client.input.resetViewport()

        override fun onToggleDragLock() {
            client.input.toggleDragLock()
        }

        override fun onReleaseDragLock() = client.input.setDragLock(false)

        override fun onPasteClipboard() {
            scope.launch {
                when (client.syncClipboardToGuest(force = true)) {
                    DisplayClient.ClipboardSyncResult.EMPTY -> {
                        showToast(activity.getString(R.string.display_clipboard_empty))
                    }

                    DisplayClient.ClipboardSyncResult.TOO_LARGE -> {
                        showToast(activity.getString(R.string.display_clipboard_too_large))
                    }

                    DisplayClient.ClipboardSyncResult.FAILED -> {
                        showToast(activity.getString(R.string.display_clipboard_failed))
                    }

                    DisplayClient.ClipboardSyncResult.SYNCED,
                    DisplayClient.ClipboardSyncResult.UNCHANGED,
                    -> {
                        delay(CLIPBOARD_PASTE_SETTLE)
                        client.input.sendKeyCombo(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_V)
                        showToast(activity.getString(R.string.display_clipboard_pasted))
                    }
                }
            }
        }

        override fun onSelectScale(scaleChoice: Float) = prefs.setScaleChoice(scaleChoice)

        override fun onSetSensitivity(sensitivity: Float) {
            if (uiState.prefs.sensitivity == sensitivity) return
            prefs.setSensitivity(sensitivity)
        }

        override fun onSetNaturalScroll(enabled: Boolean) = prefs.setNaturalScroll(enabled)

        override fun onSetAutoShowKeyboard(enabled: Boolean) = prefs.setAutoShowKeyboard(enabled)

        override fun onSetEdgePeekHandle(enabled: Boolean) = prefs.setEdgePeekHandle(enabled)

        override fun onSetMultitouchLongPress(enabled: Boolean) =
            prefs.setMultitouchLongPress(enabled)

        override fun onSelectBackKeyAction(action: DisplayPreferences.BackKeyAction) =
            prefs.setBackKeyAction(action)

        override fun onMouseButton(evdevButton: Int, pressed: Boolean) =
            client.input.setVirtualMouseButton(evdevButton, pressed)

        override fun onVirtualScroll(deltaVHiRes: Int) = client.input.scroll(deltaVHiRes)

        override fun onSendKeyTap(evdevCode: Int) = client.input.tapKey(evdevCode)

        override fun onToggleStickyModifier(evdevCode: Int) {
            client.input.toggleStickyModifier(evdevCode)
        }

        override fun onSendCombo(vararg evdevCodes: Int) = client.input.sendKeyCombo(*evdevCodes)

        override fun onOrbPositionChanged(onRight: Boolean, yFraction: Float) =
            prefs.setOrbPosition(onRight, yFraction)

        override fun onMousePodPositionChanged(xFraction: Float, yFraction: Float) =
            prefs.setMousePodPosition(xFraction, yFraction)

        override fun onRetryConnect() = client.retry()

        override fun onExit() = requestExit()
    }

    private companion object {
        const val QUICK_ZOOM_LEVEL = 1.75f
        val TOAST_DURATION = 1_800.milliseconds
        val IDLE_REVEAL_GRACE = 350.milliseconds
        val FIRST_FRAME_REVEAL_TIMEOUT = 4.seconds
        val CLIPBOARD_PASTE_SETTLE = 30.milliseconds
        val toastSeq = AtomicLong(0L)
        val visualSeq = AtomicLong(0L)
    }
}

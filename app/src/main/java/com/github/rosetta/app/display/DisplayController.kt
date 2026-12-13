package com.github.rosetta.app.display

import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.os.Build
import android.os.SystemClock
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.SurfaceHolder
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.app.MainViewModel
import com.github.rosetta.app.R
import com.github.rosetta.app.preferences.DisplayPreferences
import com.github.rosetta.sys.display.DisplayClipboardSync
import com.github.rosetta.sys.display.DisplayInputBridge
import com.github.rosetta.sys.display.DisplayInputConnection
import com.github.rosetta.sys.display.DisplayState
import com.github.rosetta.sys.display.LinuxInputCodec
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.roundToInt
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.launch

/**
 * Full-screen hardware Wayland display surface with a mobile remote-desktop Compose UI.
 * Delegates `SupervisorService` binding and `IDisplay` surface generation management to
 * [DisplaySessionClient] and renders its entire view tree (including `SurfaceView` via
 * `AndroidView` and Compose IME input) through [DisplayScreen].
 */
internal class DisplayController(
    private val activity: ComponentActivity,
    private val prefs: DisplayPreferences,
    private val target: MainViewModel.DisplayTarget,
    private val exit: () -> Unit,
) : DefaultLifecycleObserver {
    private val scope = activity.lifecycleScope.coroutineContext.let {
        CoroutineScope(it + SupervisorJob(it.job))
    }
    private var uiState by mutableStateOf(
        DisplayUiState(
            containerName = target.name,
            prefs = prefs.current ?: DisplayPreferences.Snapshot(),
            displayDensity = activity.resources.displayMetrics.density,
        ),
    )
    private val sessionClient = DisplaySessionClient(
        context = activity,
        scope = scope,
        containerId = target.containerId,
        refreshMhzProvider = ::displayRefreshMhz,
        callbacks = createSessionCallbacks(),
    )
    private val inputBridge = DisplayInputBridge(
        emit = { payload -> sessionClient.send { it.sendInputEvents(payload) } },
        callbacks = createInputCallbacks(),
    ).apply {
        density = uiState.displayDensity
    }
    private val clipboardSync = DisplayClipboardSync(activity) { mime, bytes ->
        sessionClient.send { it.setClipboard(mime, bytes) }
    }
    private val imeSink = createImeSink()
    private val actions = createActions()
    private val zoomState = mutableFloatStateOf(1.0f)
    private val touchVisualState = mutableStateOf<DisplayUiState.TouchVisualEvent?>(null)
    private var resumed by mutableStateOf(false)

    private var longPressJob: Job? = null
    private var toastJob: Job? = null
    private var lastImeVisible = false
    private var lastBackPressMs = 0L

    private val surfaceCallback = object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) =
            sessionClient.onSurfaceCreated(holder.surface)

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            inputBridge.viewWidth = width.coerceAtLeast(1)
            inputBridge.viewHeight = height.coerceAtLeast(1)
            inputBridge.density = activity.resources.displayMetrics.density
            if (sessionClient.onSurfaceChanged(holder.surface, width, height)) {
                inputBridge.resetViewport()
                zoomState.floatValue = 1.0f
            }
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) = sessionClient.onSurfaceDestroyed()
    }

    fun start() {
        activity.lifecycle.addObserver(this)
        scope.launch {
            val loaded = prefs.current ?: prefs.load()
            applyOrientation(loaded.orientation)
            inputBridge.touchMode = loaded.touchMode
            inputBridge.touchpadSensitivity = loaded.sensitivity
            inputBridge.naturalScroll = loaded.naturalScroll
            uiState = uiState.copy(prefs = loaded)
            sessionClient.start(uiState.resolvedScale)
        }
    }

    @Composable
    fun Content() {
        DisplayScreen.Content(
            dark = target.dark,
            oled = target.oled,
            surfaceCallback = surfaceCallback,
            inputBridge = inputBridge,
            imeSink = imeSink,
            state = uiState,
            zoomState = zoomState,
            touchVisualState = touchVisualState,
            actions = actions,
        )
    }

    override fun onResume(owner: LifecycleOwner) {
        resumed = true
        configureImmersiveBars()
        clipboardSync.start()
        sessionClient.reattachIfNeeded()
    }

    override fun onPause(owner: LifecycleOwner) = pauseInput()

    private fun pauseInput() {
        resumed = false
        clipboardSync.stop()
        releaseInput()
    }

    private fun releaseInput() {
        cancelLongPressTimer()
        inputBridge.releaseAll()
    }

    fun onWindowFocusChanged(hasFocus: Boolean) {
        if (hasFocus) configureImmersiveBars() else releaseInput()
    }

    fun dispatchKeyEvent(event: KeyEvent): Boolean = when (event.keyCode) {
        KeyEvent.KEYCODE_BACK -> event.isFromSource(InputDevice.SOURCE_MOUSE)
        KeyEvent.KEYCODE_VOLUME_UP, KeyEvent.KEYCODE_VOLUME_DOWN -> false
        else -> inputBridge.onKeyEvent(event)
    }

    fun close() {
        activity.lifecycle.removeObserver(this)
        if (resumed) pauseInput()
        sessionClient.close()
        scope.coroutineContext.job.cancel()
        applyKeepScreenOn(false)
        applyOrientation(DisplayPreferences.OrientationMode.AUTO)
        val controller =
            WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_DEFAULT
        controller.show(WindowInsetsCompat.Type.systemBars())
    }

    fun handleBackNavigation() {
        if (uiState.activePanel != DisplayUiState.ActivePanel.NONE) {
            uiState = uiState.copy(activePanel = DisplayUiState.ActivePanel.NONE)
            return
        }
        if (uiState.keyboardOpen || uiState.imeVisible) {
            uiState = uiState.copy(keyboardOpen = false)
            return
        }
        if (!uiState.isConnectedAndReady) {
            exit()
            return
        }
        val now = SystemClock.elapsedRealtime()
        if (now - lastBackPressMs <= BACK_EXIT_WINDOW_MS) {
            exit()
            return
        }
        lastBackPressMs = now
        showToast(activity.getString(R.string.display_back_exit_hint))
    }

    private fun displayRefreshMhz(): Int {
        val hz = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            activity.display?.mode?.refreshRate ?: 60f
        } else {
            @Suppress("DEPRECATION") // Activity.display requires API 30.
            val d = activity.windowManager.defaultDisplay
            d?.mode?.refreshRate ?: d?.refreshRate ?: 60f
        }
        return (hz * 1000f).roundToInt().coerceIn(30_000, 240_000)
    }

    private fun configureImmersiveBars() {
        val controller =
            WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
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

    private fun hasHardwareKeyboard(): Boolean =
        activity.resources.configuration.keyboard != Configuration.KEYBOARD_NOKEYS &&
            activity.resources.configuration.hardKeyboardHidden ==
            Configuration.HARDKEYBOARDHIDDEN_NO

    private fun showToast(text: String) {
        val id = toastSeq.incrementAndGet()
        uiState = uiState.copy(toast = DisplayUiState.ToastMessage(id, text))
        toastJob?.cancel()
        toastJob = scope.launch {
            delay(TOAST_DURATION_MS)
            if (uiState.toast?.id == id) uiState = uiState.copy(toast = null)
        }
    }

    private fun cancelLongPressTimer() {
        longPressJob?.cancel()
        longPressJob = null
    }

    private fun sendCombo(vararg evdevCodes: Int) {
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_KEYBOARD, evdevCodes.size * 2 + 2)
        for (code in evdevCodes) batch.add(LinuxInputCodec.EV_KEY, code, 1).syn()
        for (code in evdevCodes.reversed()) batch.add(LinuxInputCodec.EV_KEY, code, 0).syn()
        sessionClient.send { it.sendInputEvents(batch.toByteArray()) }
    }

    private fun createSessionCallbacks(): DisplaySessionClient.Callbacks =
        object : DisplaySessionClient.Callbacks {
            override fun onEndpointConnected() {
                clipboardSync.pushAndroidClipboardToGuest(force = true)
            }

            override fun onStateChanged(state: DisplayState) {
                val becameImeActive = state.imeActive && !uiState.displayState.imeActive
                val becameImeInactive = !state.imeActive && uiState.displayState.imeActive
                val nextKeyboardOpen = when {
                    becameImeActive && uiState.prefs.autoShowKeyboard && !hasHardwareKeyboard() ->
                        true

                    becameImeInactive && uiState.prefs.autoShowKeyboard -> false

                    else -> uiState.keyboardOpen
                }
                applyKeepScreenOn(state.idleInhibited)
                uiState = uiState.copy(
                    displayState = state,
                    hasAttachedOnce = uiState.hasAttachedOnce ||
                        (state.ready && state.surfaceAttached),
                    keyboardOpen = nextKeyboardOpen,
                )
            }

            override fun onUnavailable(unavailable: Boolean) {
                uiState = uiState.copy(unavailable = unavailable)
            }

            override fun onClipboardChanged(mimeType: String, data: ByteArray) {
                clipboardSync.onGuestClipboardChanged(mimeType, data)
            }

            override fun onManualImeToggle(show: Boolean) {
                uiState = uiState.copy(keyboardOpen = show)
            }
        }

    private fun applyKeepScreenOn(keepOn: Boolean) {
        if (keepOn) {
            activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    private fun createInputCallbacks(): DisplayInputBridge.Callbacks =
        object : DisplayInputBridge.Callbacks {
            override fun onViewportChanged(zoom: Float, panX: Float, panY: Float) {
                sessionClient.send { it.setViewport(zoom, panX, panY) }
                zoomState.floatValue = zoom
            }

            override fun onThreeFingerTap() {
                activity.window.decorView.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                uiState = uiState.copy(keyboardOpen = !uiState.keyboardOpen)
            }

            override fun onGestureFeedback(feedback: DisplayInputBridge.GestureFeedback) {
                val constant = when (feedback) {
                    DisplayInputBridge.GestureFeedback.RIGHT_CLICK ->
                        HapticFeedbackConstants.LONG_PRESS

                    DisplayInputBridge.GestureFeedback.DRAG_LOCK_ON,
                    DisplayInputBridge.GestureFeedback.DRAG_LOCK_OFF,
                    -> HapticFeedbackConstants.VIRTUAL_KEY
                }
                activity.window.decorView.performHapticFeedback(constant)
            }

            override fun onTouchVisual(kind: DisplayInputBridge.TouchVisual, x: Float, y: Float) {
                val id = visualSeq.incrementAndGet()
                touchVisualState.value = DisplayUiState.TouchVisualEvent(id, kind, x, y)
            }

            override fun onDragLockChanged(locked: Boolean) {
                uiState = uiState.copy(dragLocked = locked)
            }

            override fun onStickyModifiersChanged(active: Set<Int>) {
                uiState = uiState.copy(stickyModifiers = active)
            }

            override fun onScheduleLongPress(delayMs: Long, action: () -> Unit) {
                cancelLongPressTimer()
                longPressJob = scope.launch {
                    delay(delayMs)
                    longPressJob = null
                    action()
                }
            }

            override fun onCancelLongPress() = cancelLongPressTimer()
        }

    private fun createImeSink() = object : DisplayInputConnection.Sink {
        override val isGuestImeActive: Boolean get() = uiState.displayState.imeActive
        override val hasStickyModifiers: Boolean get() = inputBridge.hasStickyModifiers

        override fun sendImeCommit(
            preeditText: String,
            commitText: String,
            clearPreedit: Boolean,
            deleteBefore: Int,
            deleteAfter: Int,
        ) = sessionClient.send {
            it.sendImeCommit(preeditText, commitText, clearPreedit, deleteBefore, deleteAfter)
        }

        override fun sendAsciiFallback(text: CharSequence) = inputBridge.sendAsciiText(text)

        override fun sendKeyEvent(event: KeyEvent): Boolean = inputBridge.onKeyEvent(event)
    }

    private fun createActions() = object : DisplayUiState.Actions {
        override fun onOpenPanel(panel: DisplayUiState.ActivePanel) {
            uiState = uiState.copy(activePanel = panel)
        }

        override fun onSelectTouchMode(mode: DisplayInputBridge.TouchMode) {
            if (uiState.prefs.touchMode == mode) return
            inputBridge.touchMode = mode
            prefs.setTouchMode(mode)
            updatePrefs { copy(touchMode = mode) }
            val (nameRes, descRes) = when (mode) {
                DisplayInputBridge.TouchMode.TOUCHPAD ->
                    R.string.display_mode_pad to R.string.display_mode_pad_desc

                DisplayInputBridge.TouchMode.TOUCH_POINTER ->
                    R.string.display_mode_pointer to R.string.display_mode_pointer_desc

                DisplayInputBridge.TouchMode.MULTITOUCH ->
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

        override fun onToggleKeyboard() {
            uiState = uiState.copy(keyboardOpen = !uiState.keyboardOpen)
        }

        override fun onHideKeyboard() {
            uiState = uiState.copy(keyboardOpen = false)
        }

        override fun onImeVisibilityChanged(visible: Boolean) {
            val nextKeyboard = when {
                lastImeVisible && !visible && uiState.keyboardOpen -> false
                visible && !uiState.keyboardOpen -> true
                else -> uiState.keyboardOpen
            }
            lastImeVisible = visible
            if (uiState.imeVisible != visible || uiState.keyboardOpen != nextKeyboard) {
                uiState = uiState.copy(imeVisible = visible, keyboardOpen = nextKeyboard)
            }
        }

        override fun onToggleVirtualMouse() = onSetVirtualMouse(!uiState.prefs.showVirtualMouse)

        override fun onSetVirtualMouse(enabled: Boolean) {
            prefs.setShowVirtualMouse(enabled)
            updatePrefs { copy(showVirtualMouse = enabled) }
        }

        override fun onCycleOrientation() = onSelectOrientation(uiState.prefs.orientation.next())

        override fun onSelectOrientation(mode: DisplayPreferences.OrientationMode) {
            prefs.setOrientation(mode)
            updatePrefs { copy(orientation = mode) }
            applyOrientation(mode)
        }

        override fun onToggleQuickZoom() = if (zoomState.floatValue > 1.02f) {
            inputBridge.resetViewport()
        } else {
            inputBridge.setViewportZoom(QUICK_ZOOM_LEVEL)
        }

        override fun onSetZoom(zoom: Float) = inputBridge.setViewportZoom(zoom)

        override fun onResetZoom() = inputBridge.resetViewport()

        override fun onToggleDragLock() {
            inputBridge.toggleDragLock()
        }

        override fun onReleaseDragLock() = inputBridge.setDragLock(false)

        override fun onPasteClipboard() {
            clipboardSync.pushAndroidClipboardToGuest()
            sendCombo(LinuxInputCodec.KEY_LEFTCTRL, KEY_V)
            showToast(activity.getString(R.string.display_clipboard_pasted))
        }

        override fun onSelectScale(scaleChoice: Float) {
            prefs.setScaleChoice(scaleChoice)
            updatePrefs { copy(scaleChoice = scaleChoice) }
            sessionClient.updateScale(uiState.resolvedScale)
        }

        override fun onSetSensitivity(sensitivity: Float) {
            prefs.setSensitivity(sensitivity)
            inputBridge.touchpadSensitivity = sensitivity
            updatePrefs { copy(sensitivity = sensitivity) }
        }

        override fun onSetNaturalScroll(enabled: Boolean) {
            prefs.setNaturalScroll(enabled)
            inputBridge.naturalScroll = enabled
            updatePrefs { copy(naturalScroll = enabled) }
        }

        override fun onSetAutoShowKeyboard(enabled: Boolean) {
            prefs.setAutoShowKeyboard(enabled)
            updatePrefs { copy(autoShowKeyboard = enabled) }
        }

        override fun onSetEdgePeekHandle(enabled: Boolean) {
            prefs.setEdgePeekHandle(enabled)
            updatePrefs { copy(edgePeekHandle = enabled) }
        }

        override fun onMouseButton(evdevButton: Int, pressed: Boolean) =
            inputBridge.setVirtualMouseButton(evdevButton, pressed)

        override fun onVirtualScroll(deltaVHiRes: Int) = inputBridge.sendScroll(deltaVHiRes)

        override fun onSendKeyTap(evdevCode: Int) = inputBridge.sendKeyTap(evdevCode)

        override fun onToggleStickyModifier(evdevCode: Int) {
            inputBridge.toggleStickyModifier(evdevCode)
        }

        override fun onSendCombo(vararg evdevCodes: Int) = sendCombo(*evdevCodes)

        override fun onOrbPositionChanged(onRight: Boolean, yFraction: Float) {
            prefs.setOrbPosition(onRight, yFraction)
            updatePrefs { copy(orbOnRight = onRight, orbYFraction = yFraction) }
        }

        override fun onMousePodPositionChanged(xFraction: Float, yFraction: Float) {
            prefs.setMousePodPosition(xFraction, yFraction)
            updatePrefs { copy(mousePodXFraction = xFraction, mousePodYFraction = yFraction) }
        }

        override fun onRetryConnect() = sessionClient.retry()

        override fun onExit() = exit()
    }

    private inline fun updatePrefs(
        transform: DisplayPreferences.Snapshot.() -> DisplayPreferences.Snapshot,
    ) {
        uiState = uiState.copy(prefs = uiState.prefs.transform())
    }

    private companion object {
        const val KEY_V = 47
        const val QUICK_ZOOM_LEVEL = 1.75f
        const val BACK_EXIT_WINDOW_MS = 2_000L
        const val TOAST_DURATION_MS = 1_800L
        val toastSeq = AtomicLong(0L)
        val visualSeq = AtomicLong(0L)
    }
}

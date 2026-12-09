package com.github.rosetta.app

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.SurfaceHolder
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.sys.display.DisplayClipboardSync
import com.github.rosetta.sys.display.DisplayInputBridge
import com.github.rosetta.sys.display.DisplayInputConnection
import com.github.rosetta.sys.display.DisplayState
import com.github.rosetta.sys.display.LinuxInputCodec
import dagger.hilt.android.AndroidEntryPoint
import java.util.concurrent.atomic.AtomicLong
import javax.inject.Inject
import kotlin.math.roundToInt
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Full-screen hardware Wayland display surface with a mobile remote-desktop Compose UI.
 * Delegates `SupervisorService` binding and `IDisplay` surface generation management to
 * [DisplaySessionClient] and renders its entire view tree (including `SurfaceView` via
 * `AndroidView` and Compose IME input) through [DisplayScreen].
 */
@AndroidEntryPoint
class DisplayActivity : ComponentActivity() {
    @Inject lateinit var prefs: DisplayPreferences

    private lateinit var inputBridge: DisplayInputBridge
    private lateinit var clipboardSync: DisplayClipboardSync
    private lateinit var sessionClient: DisplaySessionClient

    private var uiState by mutableStateOf(DisplayUiState())
    private val zoomState = mutableFloatStateOf(1.0f)
    private val touchVisualState = mutableStateOf<DisplayUiState.TouchVisualEvent?>(null)
    private var resumed by mutableStateOf(false)
    private var darkTheme = true
    private var oledTheme = false
    private var resolvedScale = 2.0f

    private var longPressJob: Job? = null
    private var toastJob: Job? = null
    private var lastImeVisible = false
    private var lastBackPressMs = 0L

    @Volatile
    private var guestImeActive = false

    private val surfaceCallback = object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) =
            sessionClient.onSurfaceCreated(holder.surface)

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            inputBridge.viewWidth = width.coerceAtLeast(1)
            inputBridge.viewHeight = height.coerceAtLeast(1)
            inputBridge.density = resources.displayMetrics.density
            if (sessionClient.onSurfaceChanged(holder.surface, width, height)) {
                inputBridge.resetViewport()
                zoomState.floatValue = 1.0f
            }
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) = sessionClient.onSurfaceDestroyed()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val containerId = intent.getStringExtra(EXTRA_CONTAINER_ID).orEmpty()
        if (containerId.isBlank()) {
            finish()
            return
        }
        val containerName = intent.getStringExtra(EXTRA_CONTAINER_NAME)
            .orEmpty()
            .ifBlank { containerId.take(12) }
        darkTheme = intent.getBooleanExtra(EXTRA_DARK, true)
        oledTheme = intent.getBooleanExtra(EXTRA_OLED, false)
        val cached = prefs.current
        val initial = cached ?: DisplayPreferences.Snapshot()
        resolvedScale = initial.resolvedScale(resources.displayMetrics.density)
        if (cached != null) applyOrientation(initial.orientation)

        val barStyle = SystemBarStyle.dark(Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = barStyle, navigationBarStyle = barStyle)
        configureImmersiveBars()

        sessionClient = DisplaySessionClient(
            context = this,
            scope = lifecycleScope,
            containerId = containerId,
            refreshMhzProvider = ::displayRefreshMhz,
            callbacks = createSessionCallbacks(),
        )
        inputBridge = DisplayInputBridge(
            emit = { payload -> sessionClient.send { it.sendInputEvents(payload) } },
            callbacks = createInputCallbacks(),
        ).apply {
            density = resources.displayMetrics.density
            touchMode = initial.touchMode
            touchpadSensitivity = initial.sensitivity
            naturalScroll = initial.naturalScroll
        }
        clipboardSync = DisplayClipboardSync(this) { mime, bytes ->
            sessionClient.send { it.setClipboard(mime, bytes) }
        }
        uiState = DisplayUiState(
            containerName = containerName,
            touchMode = initial.touchMode,
            scaleChoice = initial.scaleChoice,
            resolvedScale = resolvedScale,
            sensitivity = initial.sensitivity,
            naturalScroll = initial.naturalScroll,
            showVirtualMouse = initial.showVirtualMouse,
            autoShowKeyboard = initial.autoShowKeyboard,
            edgePeekHandle = initial.edgePeekHandle,
            orientation = initial.orientation,
            orbOnRight = initial.orbOnRight,
            orbYFraction = initial.orbYFraction,
            mousePodXFraction = initial.mousePodXFraction,
            mousePodYFraction = initial.mousePodYFraction,
        )

        val imeSink = createImeSink()
        val actions = createActions()
        setContent {
            DisplayScreen.Content(
                dark = darkTheme,
                oled = oledTheme,
                resumed = resumed,
                surfaceCallback = surfaceCallback,
                inputBridge = inputBridge,
                imeSink = imeSink,
                state = uiState,
                zoomState = zoomState,
                touchVisualState = touchVisualState,
                actions = actions,
            )
        }
        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() = handleBackNavigation()
            },
        )
        if (cached != null) {
            sessionClient.start(resolvedScale)
        } else {
            lifecycleScope.launch {
                val loaded = prefs.load()
                resolvedScale = loaded.resolvedScale(resources.displayMetrics.density)
                applyOrientation(loaded.orientation)
                inputBridge.touchMode = loaded.touchMode
                inputBridge.touchpadSensitivity = loaded.sensitivity
                inputBridge.naturalScroll = loaded.naturalScroll
                uiState = uiState.copy(
                    touchMode = loaded.touchMode,
                    scaleChoice = loaded.scaleChoice,
                    resolvedScale = resolvedScale,
                    sensitivity = loaded.sensitivity,
                    naturalScroll = loaded.naturalScroll,
                    showVirtualMouse = loaded.showVirtualMouse,
                    autoShowKeyboard = loaded.autoShowKeyboard,
                    edgePeekHandle = loaded.edgePeekHandle,
                    orientation = loaded.orientation,
                    orbOnRight = loaded.orbOnRight,
                    orbYFraction = loaded.orbYFraction,
                    mousePodXFraction = loaded.mousePodXFraction,
                    mousePodYFraction = loaded.mousePodYFraction,
                )
                sessionClient.start(resolvedScale)
            }
        }
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        configureImmersiveBars()
        clipboardSync.start()
        sessionClient.reattachIfNeeded()
    }

    override fun onPause() {
        resumed = false
        cancelLongPressTimer()
        clipboardSync.stop()
        inputBridge.releaseAll()
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            configureImmersiveBars()
        } else {
            cancelLongPressTimer()
            inputBridge.releaseAll()
        }
    }

    // Activity.dispatchKeyEvent is public framework API; androidx.core marks its override restricted.
    @SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_BACK &&
            (event.source and InputDevice.SOURCE_MOUSE) != 0
        ) {
            return true
        }
        if (event.keyCode == KeyEvent.KEYCODE_VOLUME_UP ||
            event.keyCode == KeyEvent.KEYCODE_VOLUME_DOWN ||
            event.keyCode == KeyEvent.KEYCODE_BACK
        ) {
            return super.dispatchKeyEvent(event)
        }
        if (inputBridge.onKeyEvent(event)) return true
        return super.dispatchKeyEvent(event)
    }

    override fun onDestroy() {
        cancelLongPressTimer()
        toastJob?.cancel()
        toastJob = null
        sessionClient.close()
        super.onDestroy()
    }

    private fun handleBackNavigation() {
        if (uiState.activePanel != DisplayUiState.ActivePanel.NONE) {
            uiState = uiState.copy(activePanel = DisplayUiState.ActivePanel.NONE)
            return
        }
        if (uiState.keyboardOpen || uiState.imeVisible) {
            uiState = uiState.copy(keyboardOpen = false)
            return
        }
        if (!uiState.isConnectedAndReady) {
            finish()
            return
        }
        val now = SystemClock.elapsedRealtime()
        if (now - lastBackPressMs <= BACK_EXIT_WINDOW_MS) {
            finish()
            return
        }
        lastBackPressMs = now
        showToast(getString(R.string.display_back_exit_hint))
    }

    private fun displayRefreshMhz(): Int {
        val hz = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            display?.mode?.refreshRate ?: display?.refreshRate ?: 60f
        } else {
            @Suppress("DEPRECATION")
            val d = windowManager.defaultDisplay
            d?.mode?.refreshRate ?: d?.refreshRate ?: 60f
        }
        return (hz * 1000f).roundToInt().coerceIn(30_000, 240_000)
    }

    private fun configureImmersiveBars() {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun applyOrientation(mode: DisplayPreferences.OrientationMode) {
        requestedOrientation = when (mode) {
            DisplayPreferences.OrientationMode.AUTO -> ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED

            DisplayPreferences.OrientationMode.LANDSCAPE ->
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE

            DisplayPreferences.OrientationMode.PORTRAIT ->
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
        }
    }

    private fun hasHardwareKeyboard(): Boolean =
        resources.configuration.keyboard != Configuration.KEYBOARD_NOKEYS &&
            resources.configuration.hardKeyboardHidden == Configuration.HARDKEYBOARDHIDDEN_NO

    private fun showToast(text: String) {
        val id = toastSeq.incrementAndGet()
        uiState = uiState.copy(toast = DisplayUiState.ToastMessage(id, text))
        toastJob?.cancel()
        toastJob = lifecycleScope.launch {
            delay(TOAST_DURATION_MS)
            if (uiState.toast?.id == id) uiState = uiState.copy(toast = null)
        }
    }

    private fun cancelLongPressTimer() {
        longPressJob?.cancel()
        longPressJob = null
    }

    private fun sendCombo(vararg evdevCodes: Int) {
        val batch = LinuxInputCodec.Batch(evdevCodes.size * 2 + 2)
        for (code in evdevCodes) batch.add(LinuxInputCodec.EV_KEY, code, 1).syn()
        for (code in evdevCodes.reversed()) batch.add(LinuxInputCodec.EV_KEY, code, 0).syn()
        sessionClient.send { it.sendInputEvents(batch.toByteArray()) }
    }

    private fun createSessionCallbacks() = object : DisplaySessionClient.Callbacks {
        override fun onEndpointConnected() {
            runOnUiThread { clipboardSync.pushAndroidClipboardToGuest(force = true) }
        }

        override fun onStateChanged(state: DisplayState) {
            runOnUiThread {
                if (!state.ready) guestImeActive = false
                applyKeepScreenOn(state.idleInhibited)
                uiState = uiState.copy(
                    displayState = state,
                    hasAttachedOnce = uiState.hasAttachedOnce ||
                        (state.ready && state.surfaceAttached),
                    pointerLocked = state.pointerLocked,
                )
            }
        }

        override fun onUnavailable(unavailable: Boolean) {
            runOnUiThread { uiState = uiState.copy(unavailable = unavailable) }
        }

        override fun onClipboardChanged(mimeType: String, data: ByteArray) {
            runOnUiThread { clipboardSync.onGuestClipboardChanged(mimeType, data) }
        }

        override fun onPointerLockChanged(locked: Boolean) {
            runOnUiThread { uiState = uiState.copy(pointerLocked = locked) }
        }

        override fun onImeStateChanged(active: Boolean) {
            runOnUiThread {
                val becameActive = active && !guestImeActive
                guestImeActive = active
                if (becameActive &&
                    uiState.autoShowKeyboard &&
                    !hasHardwareKeyboard() &&
                    !uiState.keyboardOpen
                ) {
                    uiState = uiState.copy(keyboardOpen = true)
                }
            }
        }

        override fun onIdleInhibitChanged(inhibited: Boolean) {
            runOnUiThread { applyKeepScreenOn(inhibited) }
        }
    }

    private fun applyKeepScreenOn(keepOn: Boolean) {
        if (keepOn) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    private fun createInputCallbacks() = object : DisplayInputBridge.Callbacks {
        override fun onViewportChanged(zoom: Float, panX: Float, panY: Float) {
            sessionClient.send { it.setViewport(zoom, panX, panY) }
            zoomState.floatValue = zoom
        }

        override fun onThreeFingerTap() {
            window.decorView.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
            uiState = uiState.copy(keyboardOpen = !uiState.keyboardOpen)
        }

        override fun onGestureFeedback(feedback: DisplayInputBridge.GestureFeedback) {
            val constant = when (feedback) {
                DisplayInputBridge.GestureFeedback.RIGHT_CLICK -> HapticFeedbackConstants.LONG_PRESS

                DisplayInputBridge.GestureFeedback.DRAG_LOCK_ON,
                DisplayInputBridge.GestureFeedback.DRAG_LOCK_OFF,
                -> HapticFeedbackConstants.VIRTUAL_KEY
            }
            window.decorView.performHapticFeedback(constant)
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
            longPressJob = lifecycleScope.launch {
                delay(delayMs)
                longPressJob = null
                action()
            }
        }

        override fun onCancelLongPress() = cancelLongPressTimer()
    }

    private fun createImeSink() = object : DisplayInputConnection.Sink {
        override val isGuestImeActive: Boolean get() = guestImeActive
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
            if (uiState.touchMode == mode) return
            inputBridge.touchMode = mode
            prefs.setTouchMode(mode)
            uiState = uiState.copy(touchMode = mode)
            val (nameRes, descRes) = when (mode) {
                DisplayInputBridge.TouchMode.TOUCHPAD ->
                    R.string.display_mode_pad to R.string.display_mode_pad_desc

                DisplayInputBridge.TouchMode.TOUCH_POINTER ->
                    R.string.display_mode_pointer to R.string.display_mode_pointer_desc

                DisplayInputBridge.TouchMode.MULTITOUCH ->
                    R.string.display_mode_multitouch to R.string.display_mode_multitouch_desc
            }
            showToast(
                getString(R.string.display_mode_switched, getString(nameRes), getString(descRes)),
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

        override fun onToggleVirtualMouse() = onSetVirtualMouse(!uiState.showVirtualMouse)

        override fun onSetVirtualMouse(enabled: Boolean) {
            prefs.setShowVirtualMouse(enabled)
            uiState = uiState.copy(showVirtualMouse = enabled)
        }

        override fun onCycleOrientation() = onSelectOrientation(uiState.orientation.next())

        override fun onSelectOrientation(mode: DisplayPreferences.OrientationMode) {
            prefs.setOrientation(mode)
            uiState = uiState.copy(orientation = mode)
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
            showToast(getString(R.string.display_clipboard_pasted))
        }

        override fun onSelectScale(scaleChoice: Float) {
            prefs.setScaleChoice(scaleChoice)
            resolvedScale = if (scaleChoice > 0f) {
                scaleChoice
            } else {
                DisplayPreferences.autoScaleForDensity(resources.displayMetrics.density)
            }
            uiState = uiState.copy(scaleChoice = scaleChoice, resolvedScale = resolvedScale)
            sessionClient.updateScale(resolvedScale)
        }

        override fun onSetSensitivity(sensitivity: Float) {
            prefs.setSensitivity(sensitivity)
            inputBridge.touchpadSensitivity = sensitivity
            uiState = uiState.copy(sensitivity = sensitivity)
        }

        override fun onSetNaturalScroll(enabled: Boolean) {
            prefs.setNaturalScroll(enabled)
            inputBridge.naturalScroll = enabled
            uiState = uiState.copy(naturalScroll = enabled)
        }

        override fun onSetAutoShowKeyboard(enabled: Boolean) {
            prefs.setAutoShowKeyboard(enabled)
            uiState = uiState.copy(autoShowKeyboard = enabled)
        }

        override fun onSetEdgePeekHandle(enabled: Boolean) {
            prefs.setEdgePeekHandle(enabled)
            uiState = uiState.copy(edgePeekHandle = enabled)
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
            uiState = uiState.copy(orbOnRight = onRight, orbYFraction = yFraction)
        }

        override fun onMousePodPositionChanged(xFraction: Float, yFraction: Float) {
            prefs.setMousePodPosition(xFraction, yFraction)
            uiState = uiState.copy(mousePodXFraction = xFraction, mousePodYFraction = yFraction)
        }

        override fun onRetryConnect() = sessionClient.retry()

        override fun onExit() = finish()
    }

    companion object {
        private const val EXTRA_CONTAINER_ID = "container_id"
        private const val EXTRA_CONTAINER_NAME = "container_name"
        private const val EXTRA_DARK = "dark"
        private const val EXTRA_OLED = "oled"
        private const val KEY_V = 47
        private const val QUICK_ZOOM_LEVEL = 1.75f
        private const val BACK_EXIT_WINDOW_MS = 2_000L
        private const val TOAST_DURATION_MS = 1_800L
        private val toastSeq = AtomicLong(0L)
        private val visualSeq = AtomicLong(0L)

        fun createIntent(
            context: Context,
            containerId: String,
            containerName: String,
            dark: Boolean,
            oled: Boolean,
        ): Intent = Intent(context, DisplayActivity::class.java)
            .putExtra(EXTRA_CONTAINER_ID, containerId)
            .putExtra(EXTRA_CONTAINER_NAME, containerName)
            .putExtra(EXTRA_DARK, dark)
            .putExtra(EXTRA_OLED, oled)
    }
}

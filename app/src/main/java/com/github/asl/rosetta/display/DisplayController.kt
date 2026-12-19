package com.github.asl.rosetta.display

import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.os.Build
import android.os.ParcelFileDescriptor
import android.view.HapticFeedbackConstants
import android.view.Surface
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import com.github.asl.parcel.display.DisplayState
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.R
import com.github.asl.rosetta.dashboard.BossClient
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.sys.display.DisplayMetrics
import com.github.asl.sys.display.client.DisplayClipboardSync
import com.github.asl.sys.display.client.DisplayInputClient
import com.github.asl.sys.display.client.DisplayInputEvent
import com.github.asl.sys.display.client.DisplaySessionClient
import com.github.asl.sys.display.client.GestureFeedback
import com.github.asl.sys.display.client.SafeInsets
import com.github.asl.sys.display.client.TouchMode
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.job
import kotlinx.coroutines.launch

/**
 * Full-screen hardware KMS display controller backed by Jetpack `GameActivity`'s persistent
 * `mSurfaceView` and `runtime/display/client` ([DisplayInputClient] + [DisplaySessionClient]).
 */
internal class DisplayController(
    private val activity: ComponentActivity,
    private val bars: WindowSystemBars,
    bossClient: BossClient,
    private val surfaceFlow: StateFlow<SurfaceSlot?>,
    private val prefs: DisplayPreferences,
    private val target: MainViewModel.DisplayTarget,
    private val onReadyToReveal: () -> Unit,
    private val onRequestExit: () -> Unit,
) : DefaultLifecycleObserver {
    data class SurfaceSlot(val surface: Surface, val width: Int, val height: Int)

    private val scope = activity.lifecycleScope.coroutineContext.let {
        CoroutineScope(it + SupervisorJob(it.job))
    }
    private val inputClient = DisplayInputClient()
    private var uiState by mutableStateOf(
        DisplayUiState(
            containerName = target.name,
            prefs = prefs.snapshot.value ?: DisplayPreferences.Snapshot(),
            displayDensity = activity.resources.displayMetrics.density,
        ),
    )
    private val sessionClient = DisplaySessionClient(
        context = activity,
        bossConnector = bossConnector(bossClient),
        scope = scope,
        cleanupScope = activity.lifecycleScope,
        containerId = target.containerId,
        refreshMhzProvider = ::displayRefreshMhz,
        callbacks = createSessionCallbacks(),
    )
    private val clipboardSync = DisplayClipboardSync(activity, scope) { mime, bytes ->
        sessionClient.setClipboard(mime, bytes)
    }
    private val actions = createActions()
    private val zoomState = mutableFloatStateOf(1.0f)
    private val touchVisualState = mutableStateOf<DisplayUiState.TouchVisualEvent?>(null)

    private var appliedPrefs: DisplayPreferences.Snapshot? = null
    private var toastJob: Job? = null
    private var idleRevealJob: Job? = null
    private var firstFrameTimeoutJob: Job? = null
    private var revealed = false
    private var showedBackHint = false

    fun start() {
        activity.lifecycle.addObserver(this)
        inputClient.setDisplayActive(true)
        startInputEventLoop()
        startSurfaceObserver()
        scope.launch {
            val loaded = prefs.snapshot.value ?: prefs.load()
            applyPreferences(loaded)
            sessionClient.updateSafeInsets(inputClient.currentSafeInsets())
            sessionClient.start(uiState.resolvedScale)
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
            onCutoutInsetsChanged = ::forwardCutoutInsets,
            onImeViewportChanged = ::forwardImeViewport,
            onImeOcclusionChanged = ::forwardImeOcclusion,
            actions = actions,
        )
    }

    override fun onResume(owner: LifecycleOwner) {
        if (revealed) bars.enterImmersive()
        clipboardSync.start()
        sessionClient.reattachIfNeeded()
    }

    override fun onPause(owner: LifecycleOwner) = pauseInput()

    fun onSurfaceDestroyed() {
        sessionClient.detachSurfaceBlocking()
    }

    fun onWindowFocusChanged(hasFocus: Boolean) {
        if (hasFocus) {
            if (revealed) bars.enterImmersive()
        } else {
            inputClient.releaseAll()
        }
    }

    fun applyImmersiveBars() = bars.enterImmersive()

    fun prepareExit() {
        sessionClient.setImeOcclusion(0f)
        inputClient.setDisplayActive(false)
        inputClient.hideSoftKeyboard()
    }

    fun close() {
        activity.lifecycle.removeObserver(this)
        pauseInput()
        inputClient.close()
        sessionClient.close()
        scope.coroutineContext.job.cancel()
        applyKeepScreenOn(false)
        applyOrientation(DisplayPreferences.OrientationMode.AUTO)
    }

    fun handleBackNavigation() {
        if (uiState.activePanel != DisplayUiState.ActivePanel.NONE) {
            uiState = uiState.copy(activePanel = DisplayUiState.ActivePanel.NONE)
            return
        }
        if (uiState.keyboardOpen || uiState.imeVisible) {
            setSoftKeyboardOpen(false)
            return
        }
        if (!revealed || !uiState.isConnectedAndReady || !uiState.displayState.kmsActive) {
            requestExit()
            return
        }
        val keyLabelRes = when (uiState.prefs.backKeyAction) {
            DisplayPreferences.BackKeyAction.ESC -> {
                inputClient.sendKeyTap(EvdevKeys.KEY_ESC)
                R.string.display_back_action_esc
            }

            DisplayPreferences.BackKeyAction.ALT_LEFT -> {
                inputClient.sendKeyCombo(listOf(EvdevKeys.KEY_LEFTALT, EvdevKeys.KEY_LEFT))
                R.string.display_back_action_alt_left
            }

            DisplayPreferences.BackKeyAction.SUPER -> {
                inputClient.sendKeyTap(EvdevKeys.KEY_LEFTMETA)
                R.string.display_shortcut_overview
            }
        }
        if (!showedBackHint) {
            showedBackHint = true
            val keyLabel = activity.getString(keyLabelRes)
            showToast(activity.getString(R.string.display_back_sent_hint, keyLabel))
        }
    }

    private fun startSurfaceObserver() {
        scope.launch {
            surfaceFlow.collect { slot ->
                if (slot == null) {
                    sessionClient.onSurfaceDestroyed()
                } else {
                    val density = activity.resources.displayMetrics.density
                    inputClient.setViewMetrics(slot.width, slot.height, density)
                    if (sessionClient.onSurfaceAvailable(slot.surface, slot.width, slot.height)) {
                        inputClient.resetViewport()
                        zoomState.floatValue = 1.0f
                    }
                }
            }
        }
    }

    private fun startInputEventLoop() {
        scope.launch {
            inputClient.events().collect(::handleInputEvent)
        }
    }

    private fun handleInputEvent(event: DisplayInputEvent) {
        when (event) {
            is DisplayInputEvent.ViewportChanged -> {
                sessionClient.setViewport(event.zoom, event.panX, event.panY)
                zoomState.floatValue = event.zoom
            }

            DisplayInputEvent.ThreeFingerTap -> {
                activity.window.decorView.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                setSoftKeyboardOpen(!uiState.keyboardOpen)
            }

            is DisplayInputEvent.Gesture -> {
                val constant = when (event.feedback) {
                    GestureFeedback.RIGHT_CLICK -> HapticFeedbackConstants.LONG_PRESS

                    GestureFeedback.DRAG_LOCK_ON,
                    GestureFeedback.DRAG_LOCK_OFF,
                    GestureFeedback.THREE_FINGER_ACTION,
                    -> HapticFeedbackConstants.VIRTUAL_KEY
                }
                activity.window.decorView.performHapticFeedback(constant)
            }

            is DisplayInputEvent.Visual -> {
                val id = visualSeq.incrementAndGet()
                touchVisualState.value =
                    DisplayUiState.TouchVisualEvent(id, event.kind, event.x, event.y)
            }

            is DisplayInputEvent.DragLockChanged -> {
                uiState = uiState.copy(dragLocked = event.locked)
            }

            is DisplayInputEvent.StickyModifiersChanged -> {
                uiState = uiState.copy(stickyModifiers = event.codes)
            }

            is DisplayInputEvent.OneShotRightClickChanged -> {
                uiState = uiState.copy(oneShotRightClick = event.armed)
            }

            is DisplayInputEvent.SafeInsetsChanged -> {
                sessionClient.updateSafeInsets(event.insets)
            }

            is DisplayInputEvent.SoftKeyboardVisibilityChanged -> {
                val visible = event.visible
                val nextKeyboard = when {
                    uiState.imeVisible && !visible && uiState.keyboardOpen -> false
                    visible && !uiState.keyboardOpen -> true
                    else -> uiState.keyboardOpen
                }
                if (uiState.imeVisible != visible || uiState.keyboardOpen != nextKeyboard) {
                    uiState = uiState.copy(imeVisible = visible, keyboardOpen = nextKeyboard)
                }
            }
        }
    }

    private fun forwardCutoutInsets(insets: SafeInsets) {
        sessionClient.updateSafeInsets(insets)
    }

    private fun forwardImeViewport(
        occludedBottomPx: Int,
        cutoutTopPx: Int,
        hasCursorRect: Boolean,
        cursorTopNorm: Float,
        cursorBottomNorm: Float,
    ) {
        inputClient.updateImeViewport(
            occludedBottomPx,
            cutoutTopPx,
            hasCursorRect,
            cursorTopNorm,
            cursorBottomNorm,
            uiState.displayState.imeInsetsReserved,
        )
    }

    private fun forwardImeOcclusion(bottomFraction: Float) {
        sessionClient.setImeOcclusion(bottomFraction)
    }

    private fun setSoftKeyboardOpen(open: Boolean) {
        uiState = uiState.copy(keyboardOpen = open)
        if (open) {
            inputClient.showSoftKeyboard()
        } else {
            inputClient.hideSoftKeyboard()
        }
    }

    private fun pauseInput() {
        clipboardSync.stop()
        inputClient.releaseAll()
    }

    private fun applyPreferences(next: DisplayPreferences.Snapshot) {
        val prev = appliedPrefs
        if (prev == next) return
        appliedPrefs = next
        uiState = uiState.copy(prefs = next)
        if (prev == null || prev.orientation != next.orientation) {
            applyOrientation(next.orientation)
        }
        if (prev == null || prev.touchMode != next.touchMode) {
            inputClient.setTouchMode(next.touchMode)
        }
        if (prev == null || prev.sensitivity != next.sensitivity) {
            inputClient.setSensitivity(next.sensitivity)
        }
        if (prev == null || prev.naturalScroll != next.naturalScroll) {
            inputClient.setNaturalScroll(next.naturalScroll)
        }
        if (prev == null || prev.multitouchLongPress != next.multitouchLongPress) {
            inputClient.setMultitouchLongPress(next.multitouchLongPress)
        }
        if (prev != null && prev.scaleChoice != next.scaleChoice) {
            sessionClient.updateScale(uiState.resolvedScale)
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

    private fun displayRefreshMhz(): Int {
        val hz = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            activity.display?.mode?.refreshRate ?: 60f
        } else {
            @Suppress("DEPRECATION") // Activity.display requires API 30.
            val d = activity.windowManager.defaultDisplay
            d?.mode?.refreshRate ?: d?.refreshRate ?: 60f
        }
        return DisplayMetrics.refreshRateMilliHz(hz)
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

    private fun createSessionCallbacks(): DisplaySessionClient.Callbacks =
        object : DisplaySessionClient.Callbacks {
            override fun onEndpointConnected(inputChannel: ParcelFileDescriptor?) {
                if (inputChannel != null) {
                    inputClient.attachInputChannel(inputChannel)
                }
                clipboardSync.pushAndroidClipboardToGuest(force = true)
            }

            override fun onEndpointDisconnected() {
                inputClient.detachInputChannel()
            }

            override fun onStateChanged(state: DisplayState) {
                val becameImeActive = state.imeActive && !uiState.displayState.imeActive
                val becameImeInactive = !state.imeActive && uiState.displayState.imeActive
                inputClient.setGuestImeState(state.imeActive, state.imeContentPurpose)
                val autoShow =
                    becameImeActive && uiState.prefs.autoShowKeyboard && !hasHardwareKeyboard()
                val autoHide = becameImeInactive && uiState.prefs.autoShowKeyboard
                if (autoShow) {
                    setSoftKeyboardOpen(true)
                } else if (autoHide) {
                    setSoftKeyboardOpen(false)
                }
                applyKeepScreenOn(state.idleInhibited)
                uiState = uiState.copy(
                    displayState = state,
                    hasAttachedOnce = uiState.hasAttachedOnce ||
                        (state.ready && state.surfaceAttached),
                )
                if (state.firstFramePresented) {
                    triggerRevealOnce()
                } else if (state.ready && state.surfaceAttached && !revealed) {
                    if (!state.kmsActive) {
                        if (idleRevealJob == null) {
                            idleRevealJob = scope.launch {
                                delay(IDLE_REVEAL_GRACE_MS)
                                triggerRevealOnce()
                            }
                        }
                    } else if (firstFrameTimeoutJob == null) {
                        firstFrameTimeoutJob = scope.launch {
                            delay(FIRST_FRAME_REVEAL_TIMEOUT_MS)
                            triggerRevealOnce()
                        }
                    }
                }
            }

            override fun onUnavailable(reason: DisplaySessionClient.UnavailableReason?) {
                uiState = uiState.copy(unavailableReason = reason)
                if (reason != null) triggerRevealOnce()
            }

            override fun onClipboardChanged(mimeType: String, data: ByteArray) {
                clipboardSync.onGuestClipboardChanged(mimeType, data)
            }

            override fun onManualImeToggle(show: Boolean) {
                setSoftKeyboardOpen(show)
            }
        }

    private fun applyKeepScreenOn(keepOn: Boolean) {
        if (keepOn) {
            activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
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

        override fun onToggleKeyboard() = setSoftKeyboardOpen(!uiState.keyboardOpen)

        override fun onHideKeyboard() = setSoftKeyboardOpen(false)

        override fun onToggleOneShotRightClick() {
            inputClient.setOneShotRightClick(!uiState.oneShotRightClick)
        }

        override fun onCancelOneShotRightClick() {
            inputClient.setOneShotRightClick(false)
        }

        override fun onToggleVirtualMouse() = onSetVirtualMouse(!uiState.prefs.showVirtualMouse)

        override fun onSetVirtualMouse(enabled: Boolean) = prefs.setShowVirtualMouse(enabled)

        override fun onCycleOrientation() = onSelectOrientation(uiState.prefs.orientation.next())

        override fun onSelectOrientation(mode: DisplayPreferences.OrientationMode) =
            prefs.setOrientation(mode)

        override fun onToggleQuickZoom() = if (zoomState.floatValue > 1.02f) {
            inputClient.resetViewport()
        } else {
            inputClient.setViewportZoom(QUICK_ZOOM_LEVEL)
        }

        override fun onSetZoom(zoom: Float) = inputClient.setViewportZoom(zoom)

        override fun onResetZoom() = inputClient.resetViewport()

        override fun onToggleDragLock() {
            inputClient.toggleDragLock()
        }

        override fun onReleaseDragLock() = inputClient.setDragLock(false)

        override fun onPasteClipboard() {
            scope.launch {
                when (clipboardSync.syncAndroidClipboardToGuest(force = true)) {
                    DisplayClipboardSync.SyncResult.EMPTY -> {
                        showToast(activity.getString(R.string.display_clipboard_empty))
                    }

                    DisplayClipboardSync.SyncResult.TOO_LARGE -> {
                        showToast(activity.getString(R.string.display_clipboard_too_large))
                    }

                    DisplayClipboardSync.SyncResult.FAILED -> {
                        showToast(activity.getString(R.string.display_clipboard_failed))
                    }

                    DisplayClipboardSync.SyncResult.SYNCED,
                    DisplayClipboardSync.SyncResult.UNCHANGED,
                    -> {
                        delay(CLIPBOARD_PASTE_SETTLE_MS)
                        inputClient.sendKeyCombo(
                            listOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_V),
                        )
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
            inputClient.setVirtualMouseButton(evdevButton, pressed)

        override fun onVirtualScroll(deltaVHiRes: Int) = inputClient.sendScroll(deltaVHiRes, 0)

        override fun onSendKeyTap(evdevCode: Int) = inputClient.sendKeyTap(evdevCode)

        override fun onToggleStickyModifier(evdevCode: Int) {
            inputClient.toggleStickyModifier(evdevCode)
        }

        override fun onSendCombo(vararg evdevCodes: Int) =
            inputClient.sendKeyCombo(evdevCodes.toList())

        override fun onOrbPositionChanged(onRight: Boolean, yFraction: Float) =
            prefs.setOrbPosition(onRight, yFraction)

        override fun onMousePodPositionChanged(xFraction: Float, yFraction: Float) =
            prefs.setMousePodPosition(xFraction, yFraction)

        override fun onRetryConnect() = sessionClient.retry()

        override fun onExit() = requestExit()
    }

    private fun bossConnector(bossClient: BossClient) = DisplaySessionClient.BossConnector {
        val lease = bossClient.acquire(startForeground = false)
        object : DisplaySessionClient.BossLease {
            override val state = lease.state.map { state ->
                when (state) {
                    BossClient.State.Disconnected -> DisplaySessionClient.BossState.Disconnected

                    BossClient.State.Connecting -> DisplaySessionClient.BossState.Connecting

                    BossClient.State.Reconnecting -> DisplaySessionClient.BossState.Reconnecting

                    is BossClient.State.Connected ->
                        DisplaySessionClient.BossState.Connected(state.boss)

                    is BossClient.State.Failed -> DisplaySessionClient.BossState.Failed(
                        bindingDied = state.failure == BossClient.Failure.BINDING_DIED,
                    )
                }
            }

            override fun retry() = lease.retry()

            override fun close() = lease.close()
        }
    }

    private companion object {
        const val QUICK_ZOOM_LEVEL = 1.75f
        const val TOAST_DURATION_MS = 1_800L
        const val IDLE_REVEAL_GRACE_MS = 350L
        const val FIRST_FRAME_REVEAL_TIMEOUT_MS = 4_000L
        const val CLIPBOARD_PASTE_SETTLE_MS = 30L
        val toastSeq = AtomicLong(0L)
        val visualSeq = AtomicLong(0L)
    }
}

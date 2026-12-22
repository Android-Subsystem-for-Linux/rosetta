package com.github.asl.sys.display.client

import android.content.res.Configuration
import android.os.ParcelFileDescriptor
import android.view.HapticFeedbackConstants
import android.view.WindowManager
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import com.github.asl.parcel.display.DisplayState
import com.github.asl.process.BossClient
import com.github.asl.sys.display.DisplayMetrics
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Turnkey foreground display client for a guest container.
 *
 * Orchestrates [DisplayActivity]'s hardware surface and focus/lifecycle hooks, [BossClient]
 * endpoint discovery and generation-guarded `DisplayControl` attachment, UniFFI
 * [DisplayInputClient] (`SOCK_SEQPACKET` input + `ALooper` UI events), display cutout and
 * system-gesture handling, bidirectional clipboard sync, soft-keyboard state reconciliation,
 * haptics, rotation animation, and `FLAG_KEEP_SCREEN_ON`.
 */
class DisplayClient(
    private val activity: DisplayActivity,
    containerId: String,
    initialScale: Float =
        DisplayMetrics.defaultHiDpiScale(activity.resources.displayMetrics.density),
    initialCutoutMode: CutoutMode = CutoutMode.AVOID,
    bossClient: BossClient = BossClient.from(activity),
) : AutoCloseable {
    enum class UnavailableReason { BIND_FAILED, NOT_FOUND, DISCONNECTED }

    enum class ClipboardSyncResult { SYNCED, UNCHANGED, EMPTY, TOO_LARGE, FAILED }

    /** How the guest output relates to display cutouts. */
    enum class CutoutMode {
        /** Shrink the surface by the cutout insets so no part of the desktop sits under a cutout. */
        AVOID,

        /** Fill the whole window and report the cutout to the guest as a safe area. */
        EXTEND,
    }

    data class State(
        val display: DisplayState = DisplayState(),
        val hasAttachedOnce: Boolean = false,
        val unavailableReason: UnavailableReason? = null,
        val dragLocked: Boolean = false,
        val oneShotRightClick: Boolean = false,
        val keyboardOpen: Boolean = false,
        val imeVisible: Boolean = false,
        val stickyModifiers: Set<Int> = emptySet(),
    ) {
        val unavailable: Boolean get() = unavailableReason != null

        val isConnectedAndReady: Boolean
            get() = !unavailable && display.ready && (display.surfaceAttached || hasAttachedOnce)

        internal fun withDisplayState(next: DisplayState): State = copy(
            display = next,
            hasAttachedOnce = hasAttachedOnce || (next.ready && next.surfaceAttached),
        )

        internal fun withImeVisibility(visible: Boolean): State {
            val nextKeyboard = when {
                imeVisible && !visible && keyboardOpen -> false
                visible && !keyboardOpen -> true
                else -> keyboardOpen
            }
            return if (imeVisible == visible && keyboardOpen == nextKeyboard) {
                this
            } else {
                copy(imeVisible = visible, keyboardOpen = nextKeyboard)
            }
        }

        internal fun autoKeyboardAction(
            next: DisplayState,
            autoShowKeyboard: Boolean,
            hasHardwareKeyboard: Boolean,
        ): Boolean? {
            if (!autoShowKeyboard) return null
            return when {
                next.imeActive && !display.imeActive && !hasHardwareKeyboard -> true
                !next.imeActive && display.imeActive -> false
                else -> null
            }
        }
    }

    private val scope = activity.lifecycleScope.coroutineContext.let {
        CoroutineScope(it + SupervisorJob(it.job))
    }

    /** Native UniFFI input control handle exposed directly without method forwarding. */
    val input = DisplayInputClient()

    private val _state = MutableStateFlow(State())
    val state: StateFlow<State> = _state.asStateFlow()

    private val _zoom = MutableStateFlow(1.0f)
    val zoom: StateFlow<Float> = _zoom.asStateFlow()

    private val _touchVisuals = MutableSharedFlow<DisplayInputEvent.TouchVisual>(
        extraBufferCapacity = TOUCH_VISUAL_BUFFER,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    val touchVisuals: SharedFlow<DisplayInputEvent.TouchVisual> = _touchVisuals.asSharedFlow()

    var autoShowKeyboard: Boolean = true

    private val cutoutModeFlow = MutableStateFlow(initialCutoutMode)
    var cutoutMode: CutoutMode
        get() = cutoutModeFlow.value
        set(value) {
            cutoutModeFlow.value = value
            if (started && !closed) {
                activity.avoidDisplayCutout = value == CutoutMode.AVOID
            }
        }

    private val connection = DisplayConnection(
        activity = activity,
        bossClient = bossClient,
        scope = scope,
        containerId = containerId,
        initialScale = initialScale,
        client = this,
    )
    private val clipboardSync = DisplayClipboardSync(activity, scope, connection::setClipboard)
    private val edgeTracker = DisplayEdgeTracker(activity, input, connection::updateSafeArea)
    private var savedRotationAnimation: Int? = null
    private val lifecycleObserver = object : DefaultLifecycleObserver {
        override fun onResume(owner: LifecycleOwner) {
            clipboardSync.start()
            connection.reattachIfNeeded()
        }

        override fun onPause(owner: LifecycleOwner) = pauseInput()

        override fun onDestroy(owner: LifecycleOwner) = close()
    }

    private var surfaceDestroyHandle: AutoCloseable? = null
    private var focusHandle: AutoCloseable? = null
    private var started = false
    private var closed = false

    fun start() {
        if (started || closed) return
        started = true
        input.setDisplayActive(true)
        activity.avoidDisplayCutout = cutoutMode == CutoutMode.AVOID
        applyRotationAnimation(WindowManager.LayoutParams.ROTATION_ANIMATION_CROSSFADE)
        activity.lifecycle.addObserver(lifecycleObserver)
        surfaceDestroyHandle = activity.addOnBeforeSurfaceDestroyedListener {
            connection.detachSurfaceBlocking()
        }
        focusHandle = activity.addOnWindowFocusChangedListener { hasFocus ->
            if (!hasFocus) input.releaseAll()
        }
        startInputEventLoop()
        startSurfaceObserver()
        edgeTracker.start(scope = scope, mode = cutoutModeFlow)
        connection.start()
    }

    fun retry() = connection.retry()

    fun updateScale(scale: Float) = connection.updateScale(scale)

    fun setImeOcclusion(bottomFraction: Float) = connection.setImeOcclusion(bottomFraction)

    fun setSoftKeyboardOpen(open: Boolean) {
        _state.update { it.copy(keyboardOpen = open) }
        if (open) {
            input.showSoftKeyboard()
        } else {
            input.hideSoftKeyboard()
        }
    }

    suspend fun syncClipboardToGuest(force: Boolean = false): ClipboardSyncResult =
        clipboardSync.syncAndroidClipboardToGuest(force)

    fun prepareExit() {
        connection.setImeOcclusion(0f)
        input.setDisplayActive(false)
        setSoftKeyboardOpen(false)
    }

    override fun close() {
        if (closed) return
        closed = true
        activity.lifecycle.removeObserver(lifecycleObserver)
        surfaceDestroyHandle?.close()
        surfaceDestroyHandle = null
        focusHandle?.close()
        focusHandle = null
        pauseInput()
        input.shutdown()
        input.close()
        connection.close()
        scope.coroutineContext.job.cancel()
        edgeTracker.close()
        savedRotationAnimation?.let(::applyRotationAnimation)
        applyKeepScreenOn(false)
    }

    internal fun onConnectionAttached(inputChannel: ParcelFileDescriptor?) {
        if (closed) {
            runCatching { inputChannel?.close() }.onFailure {}
            return
        }
        if (inputChannel != null) {
            attachInputChannel(inputChannel)
        }
        clipboardSync.pushAndroidClipboardToGuest(force = true)
    }

    internal fun onConnectionDetached() {
        if (!closed) {
            input.detachInputChannel()
        }
    }

    internal fun onDisplayStateChanged(next: DisplayState) {
        if (closed) return
        val autoAction = _state.value.autoKeyboardAction(
            next = next,
            autoShowKeyboard = autoShowKeyboard,
            hasHardwareKeyboard = hasHardwareKeyboard(),
        )
        input.setGuestImeState(next.imeActive, next.imeContentPurpose)
        if (autoAction != null) {
            setSoftKeyboardOpen(autoAction)
        }
        applyKeepScreenOn(next.idleInhibited)
        _state.update { it.withDisplayState(next) }
    }

    internal fun onUnavailableChanged(reason: UnavailableReason?) {
        _state.update { it.copy(unavailableReason = reason) }
    }

    internal fun onGuestClipboardChanged(mimeType: String, data: ByteArray) =
        clipboardSync.onGuestClipboardChanged(mimeType, data)

    internal fun onManualImeToggle(show: Boolean) = setSoftKeyboardOpen(show)

    private fun startSurfaceObserver() {
        scope.launch {
            activity.displaySurface.collect { slot ->
                if (slot == null) {
                    connection.onSurfaceDestroyed()
                } else {
                    // Skip intermediate surface sizes emitted while cutout margins are still
                    // taking effect so the guest never receives a throwaway modeset.
                    val margins = activity.displaySurfaceMargins
                    val root = activity.displayRoot
                    val sizePending = root.width > 0 && root.height > 0 && (
                        slot.width + margins.left + margins.right != root.width ||
                            slot.height + margins.top + margins.bottom != root.height
                        )
                    if (sizePending) {
                        return@collect
                    }
                    val density = activity.resources.displayMetrics.density
                    input.setViewMetrics(slot.width, slot.height, density)
                    if (connection.onSurfaceAvailable(slot.surface, slot.width, slot.height)) {
                        input.resetViewport()
                        _zoom.value = 1.0f
                    }
                }
            }
        }
    }

    private fun startInputEventLoop() {
        scope.launch {
            while (isActive) {
                val next = withContext(Dispatchers.IO) {
                    try {
                        input.waitNextEvent()
                    } catch (_: IllegalStateException) {
                        null
                    }
                } ?: break
                handleInputEvent(next)
            }
        }
    }

    private fun handleInputEvent(event: DisplayInputEvent) {
        when (event) {
            is DisplayInputEvent.ViewportChanged -> {
                connection.setViewport(event.zoom, event.panX, event.panY)
                _zoom.value = event.zoom
            }

            DisplayInputEvent.ThreeFingerTap -> {
                activity.window.decorView.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                setSoftKeyboardOpen(!_state.value.keyboardOpen)
            }

            is DisplayInputEvent.GestureFeedback -> {
                val constant = when (event.feedback) {
                    GestureFeedback.RIGHT_CLICK -> HapticFeedbackConstants.LONG_PRESS

                    GestureFeedback.DRAG_LOCK_ON,
                    GestureFeedback.DRAG_LOCK_OFF,
                    GestureFeedback.THREE_FINGER_ACTION,
                    -> HapticFeedbackConstants.VIRTUAL_KEY
                }
                activity.window.decorView.performHapticFeedback(constant)
            }

            is DisplayInputEvent.TouchVisual -> {
                _touchVisuals.tryEmit(event)
            }

            is DisplayInputEvent.DragLockChanged -> {
                _state.update { it.copy(dragLocked = event.locked) }
            }

            is DisplayInputEvent.StickyModifiersChanged -> {
                _state.update { it.copy(stickyModifiers = event.codes.toSet()) }
            }

            is DisplayInputEvent.OneShotRightClickChanged -> {
                _state.update { it.copy(oneShotRightClick = event.armed) }
            }

            is DisplayInputEvent.SoftKeyboardVisibilityChanged -> {
                _state.update { it.withImeVisibility(event.visible) }
            }
        }
    }

    private fun attachInputChannel(channel: ParcelFileDescriptor) {
        val fd = channel.detachFd()
        if (fd < 0) return
        try {
            input.attachInputChannelFd(fd)
        } catch (error: IllegalStateException) {
            // Native handle was already destroyed before entering Rust; close the detached fd.
            ParcelFileDescriptor.adoptFd(fd).close()
            throw error
        }
    }

    private fun pauseInput() {
        clipboardSync.stop()
        input.releaseAll()
    }

    private fun hasHardwareKeyboard(): Boolean =
        activity.resources.configuration.keyboard != Configuration.KEYBOARD_NOKEYS &&
            activity.resources.configuration.hardKeyboardHidden ==
            Configuration.HARDKEYBOARDHIDDEN_NO

    /**
     * Guest outputs re-render at the new resolution after a rotation, so the system's rotating
     * snapshot of the old frame looks stretched; a crossfade hides the hand-off instead.
     */
    private fun applyRotationAnimation(animation: Int) {
        val attributes = activity.window.attributes
        if (savedRotationAnimation == null) savedRotationAnimation = attributes.rotationAnimation
        attributes.rotationAnimation = animation
        activity.window.attributes = attributes
    }

    private fun applyKeepScreenOn(keepOn: Boolean) {
        if (keepOn) {
            activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    companion object {
        private const val TOUCH_VISUAL_BUFFER = 8

        fun DisplayInputClient.scroll(verticalHiRes: Int) = scroll(verticalHiRes, 0)

        fun DisplayInputClient.sendKeyCombo(vararg evdevCodes: Int) =
            sendKeyCombo(evdevCodes.toList())
    }
}

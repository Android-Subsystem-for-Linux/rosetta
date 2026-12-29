package com.github.asl.sys.graphics.client

import android.content.res.Configuration
import android.os.ParcelFileDescriptor
import android.view.WindowManager
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import com.github.asl.parcel.graphics.DisplayState
import com.github.asl.sys.graphics.DisplayMetrics
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.job
import kotlinx.coroutines.launch

/**
 * Turnkey foreground display client for a guest container.
 *
 * Orchestrates [DisplayActivity]'s hardware surface and focus/lifecycle hooks, `SupervisorClient`
 * endpoint discovery and generation-guarded `GraphicsControl` attachment, single-surface external
 * [ExternalDisplayPresentation] switching and companion-mode guardrails, UniFFI
 * [DisplayInputClient] (`SOCK_SEQPACKET` input + `ALooper` UI events), display cutout and
 * system-gesture handling, bidirectional clipboard sync, soft-keyboard state reconciliation,
 * stylus barrel double-click handling, haptics, rotation animation, and `FLAG_KEEP_SCREEN_ON`.
 */
class DisplayClient(
    private val activity: DisplayActivity,
    containerId: String,
    initialScale: Float =
        DisplayMetrics.defaultHiDpiScale(activity.resources.displayMetrics.density),
    initialCutoutMode: CutoutMode = CutoutMode.AVOID,
    externalDisplayObserver: ExternalDisplayObserver? = null,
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

    /** Policy controlling how Presentation projection cooperates with OEM/Android desktop modes. */
    enum class ExternalDisplayMode { AUTO, FORCE_PRESENTATION, NATIVE_DESKTOP }

    /** Guest KMS resolution & HiDPI scaling preset while projecting to an external display. */
    enum class ExternalResolutionPreset {
        AUTO,
        FIT_1080P,
        FIT_1440P,
        FIT_720P,
        NATIVE_1X,
        NATIVE_2X,
    }

    /** Snapshot of a candidate or active external display. */
    data class ExternalDisplayInfo(
        val displayId: Int,
        val name: String,
        val width: Int,
        val height: Int,
        val refreshHz: Float,
        val isSimulated: Boolean,
    )

    /** Observable state for Dashboard plug-in banners and active external projection. */
    data class ExternalDisplaySnapshot(
        val availableDisplay: ExternalDisplayInfo? = null,
        val isYieldedToDesktop: Boolean = false,
        val isProjecting: Boolean = false,
        val activeDisplay: ExternalDisplayInfo? = null,
        val pendingAutoProject: Boolean = false,
        val bannerDismissedDisplayId: Int? = null,
    ) {
        val shouldShowBanner: Boolean
            get() = availableDisplay != null &&
                !isYieldedToDesktop &&
                !isProjecting &&
                bannerDismissedDisplayId != availableDisplay.displayId
    }

    /**
     * Activity-scoped external display observer usable before a [DisplayClient] session opens
     * (for example on the Dashboard) and optionally shared with [DisplayClient].
     */
    interface ExternalDisplayObserver : AutoCloseable {
        val state: StateFlow<ExternalDisplaySnapshot>
        var externalDisplayMode: ExternalDisplayMode
        var autoProject: Boolean

        fun refresh()

        fun dismissBanner()

        fun consumePendingAutoProject(): Boolean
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
        val isProjectingExternal: Boolean = false,
        val pointerCaptured: Boolean = false,
        val expressMmbArmed: Boolean = false,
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

    private val ownedExternalMonitor: ExternalDisplayMonitor? =
        if (externalDisplayObserver is ExternalDisplayMonitor) {
            null
        } else {
            ExternalDisplayMonitor(activity)
        }

    private val externalMonitor: ExternalDisplayMonitor =
        (externalDisplayObserver as? ExternalDisplayMonitor) ?: checkNotNull(ownedExternalMonitor)

    private val _state = MutableStateFlow(State(pointerCaptured = activity.pointerCaptured.value))
    val state: StateFlow<State> = _state.asStateFlow()

    val externalDisplay: StateFlow<ExternalDisplaySnapshot> = externalMonitor.state

    private val connection = DisplayConnection(
        activity = activity,
        scope = scope,
        containerId = containerId,
        initialScale = initialScale,
        client = this,
    )
    private val inputBridge = DisplayInputBridge(
        activity = activity,
        scope = scope,
        input = input,
        onViewportChanged = connection::setViewport,
        onToggleSoftKeyboard = { setSoftKeyboardOpen(!_state.value.keyboardOpen) },
        onStateMutation = { mutate -> _state.update(mutate) },
    )
    private val projection = ExternalProjectionController(
        activity = activity,
        connection = connection,
        monitor = externalMonitor,
        input = input,
        onStateChanged = ::handleExternalProjectionStateChanged,
        onZoomReset = inputBridge::resetZoom,
        onSyncPhoneGeometry = inputBridge::syncPhoneMetricsAndGeometry,
        onReattachPhoneSurface = ::reattachPhoneSurfaceIfSettled,
    )
    private val clipboardSync = DisplayClipboardSync(activity, scope, connection::setClipboard)
    private val edgeTracker = DisplayEdgeTracker(activity, input, connection::updateSafeArea)

    val zoom: StateFlow<Float> = inputBridge.zoom
    val tabletActiveArea: StateFlow<TabletActiveArea> = inputBridge.tabletActiveArea
    val stylusIndicator: StateFlow<StylusIndicator> = inputBridge.stylusIndicator
    val touchVisuals: SharedFlow<DisplayInputEvent.TouchVisual> = inputBridge.touchVisuals

    var autoShowKeyboard: Boolean = true

    private val cutoutModeFlow = MutableStateFlow(initialCutoutMode)
    var cutoutMode: CutoutMode
        get() = cutoutModeFlow.value
        set(value) {
            cutoutModeFlow.value = value
            if (started && !closed && !projection.isProjecting.value) {
                activity.avoidDisplayCutout = value == CutoutMode.AVOID
            }
        }

    var externalDisplayMode: ExternalDisplayMode
        get() = externalMonitor.externalDisplayMode
        set(value) {
            externalMonitor.externalDisplayMode = value
        }

    var externalAutoProject: Boolean
        get() = externalMonitor.autoProject
        set(value) {
            externalMonitor.autoProject = value
        }

    var externalResolutionPreset: ExternalResolutionPreset
        get() = projection.resolutionPreset
        set(value) {
            projection.resolutionPreset = value
        }

    private var savedRotationAnimation: Int? = null
    private val lifecycleObserver = object : DefaultLifecycleObserver {
        override fun onResume(owner: LifecycleOwner) {
            clipboardSync.start()
            projection.onActivityResume()
            connection.surfaces.reattachIfNeeded()
        }

        override fun onPause(owner: LifecycleOwner) {
            projection.onActivityPause()
            pauseInput()
        }

        override fun onDestroy(owner: LifecycleOwner) = close()
    }

    private var surfaceDestroyHandle: AutoCloseable? = null
    private var started = false
    private var closed = false

    fun start() {
        if (started || closed) return
        started = true
        activity.avoidDisplayCutout = cutoutMode == CutoutMode.AVOID
        applyRotationAnimation(WindowManager.LayoutParams.ROTATION_ANIMATION_CROSSFADE)
        activity.lifecycle.addObserver(lifecycleObserver)
        surfaceDestroyHandle = activity.addOnBeforeSurfaceDestroyedListener {
            connection.surfaces.detachPhoneSurfaceBlocking()
        }
        inputBridge.start()
        projection.start()
        startSurfaceObserver()
        edgeTracker.start(
            scope = scope,
            mode = cutoutModeFlow,
            projectingExternal = projection.isProjecting,
        )
        connection.start()
    }

    fun retry() = connection.retry()

    fun updateScale(scale: Float) = connection.surfaces.updatePhoneScale(scale)

    fun setImeOcclusion(bottomFraction: Float) = connection.setImeOcclusion(bottomFraction)

    fun startExternalProjection(): Boolean = projection.startProjection()

    fun stopExternalProjection() = projection.stopProjection(reattachPhone = true)

    fun dismissExternalDisplayBanner() = externalMonitor.dismissBanner()

    fun requestPointerCapture(onTimeoutFallback: (() -> Unit)? = null): Boolean =
        activity.requestPointerCapture(onTimeoutFallback)

    fun releasePointerCapture() = activity.releasePointerCapture()

    fun setPhoneScreenBrightness(brightness: Float) = activity.setPhoneScreenBrightness(brightness)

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
        projection.stopProjection(reattachPhone = false)
        activity.releasePointerCapture()
        activity.setPhoneScreenBrightness(WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE)
        activity.setKeyboardCaptureEnabled(false)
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
        projection.close()
        ownedExternalMonitor?.close()
        activity.releasePointerCapture()
        activity.setPhoneScreenBrightness(WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE)
        activity.setKeyboardCaptureEnabled(false)
        clipboardSync.stop()
        inputBridge.close()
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
            inputBridge.attachChannel(inputChannel)
        }
        inputBridge.syncPhoneMetricsAndGeometry()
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
        _state.update { it.withDisplayState(next) }
        reconcileKeepScreenOn()
    }

    internal fun onUnavailableChanged(reason: UnavailableReason?) {
        _state.update { it.copy(unavailableReason = reason) }
    }

    internal fun onGuestClipboardChanged(mimeType: String, data: ByteArray) =
        clipboardSync.onGuestClipboardChanged(mimeType, data)

    internal fun onManualImeToggle(show: Boolean) = setSoftKeyboardOpen(show)

    private fun handleExternalProjectionStateChanged(projecting: Boolean) {
        // Synchronously update cutout margins before reattachPhoneSurfaceIfSettled evaluates
        // surface settlement, preventing a pre-margin throwaway modeset when returning to phone.
        activity.avoidDisplayCutout = !projecting && cutoutMode == CutoutMode.AVOID
        _state.update { it.copy(isProjectingExternal = projecting) }
        reconcileKeepScreenOn()
    }

    private fun startSurfaceObserver() {
        scope.launch {
            activity.displaySurface.collect { slot ->
                if (slot == null) {
                    if (!projection.isProjecting.value) {
                        connection.surfaces.onPhoneSurfaceDestroyed()
                    }
                    return@collect
                }
                if (!projection.isProjecting.value &&
                    !DisplayEdgeTracker.isSurfaceSizeSettled(
                        surface = slot,
                        margins = activity.displaySurfaceMargins,
                        root = activity.displayRoot,
                    )
                ) {
                    return@collect
                }
                inputBridge.syncPhoneMetricsAndGeometry(slot)
                if (!projection.isProjecting.value &&
                    connection.surfaces.onPhoneSurfaceAvailable(
                        slot.surface,
                        slot.width,
                        slot.height,
                    )
                ) {
                    inputBridge.resetZoom()
                }
            }
        }
    }

    private fun reattachPhoneSurfaceIfSettled() {
        if (closed || projection.isProjecting.value) return
        val slot = activity.displaySurface.value ?: return
        if (!DisplayEdgeTracker.isSurfaceSizeSettled(
                surface = slot,
                margins = activity.displaySurfaceMargins,
                root = activity.displayRoot,
            )
        ) {
            return
        }
        inputBridge.syncPhoneMetricsAndGeometry(slot)
        if (connection.surfaces.onPhoneSurfaceAvailable(slot.surface, slot.width, slot.height)) {
            inputBridge.resetZoom()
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

    private fun reconcileKeepScreenOn() {
        val s = _state.value
        applyKeepScreenOn(s.display.idleInhibited || s.isProjectingExternal)
    }

    private fun applyKeepScreenOn(keepOn: Boolean) {
        if (keepOn) {
            activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    companion object {
        /** Creates an activity-scoped external display observer (e.g. for Dashboard banners). */
        fun createExternalDisplayObserver(activity: DisplayActivity): ExternalDisplayObserver =
            ExternalDisplayMonitor(activity)

        fun DisplayInputClient.scroll(verticalHiRes: Int) = scroll(verticalHiRes, 0)

        fun DisplayInputClient.sendKeyCombo(vararg evdevCodes: Int) =
            sendKeyCombo(evdevCodes.toList())
    }
}

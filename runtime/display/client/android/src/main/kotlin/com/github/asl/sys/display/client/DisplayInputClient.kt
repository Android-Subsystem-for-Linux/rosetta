package com.github.asl.sys.display.client

import android.os.ParcelFileDescriptor
import com.github.asl.sys.display.client.bindings.DisplayInputEvent as NativeEvent
import com.github.asl.sys.display.client.bindings.GestureFeedback as NativeGestureFeedback
import com.github.asl.sys.display.client.bindings.NativeDisplayClient
import com.github.asl.sys.display.client.bindings.SafeInsets as NativeSafeInsets
import com.github.asl.sys.display.client.bindings.TouchMode as NativeTouchMode
import com.github.asl.sys.display.client.bindings.TouchVisual as NativeTouchVisual
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Activity-side client wrapping `libasl.display.client.so`'s Jetpack `GameActivity` native input
 * and `GameTextInput` IME engine.
 *
 * Encapsulates UniFFI handle lifecycle, [ParcelFileDescriptor] ownership handoff for the direct
 * `SOCK_SEQPACKET` input channel, and coroutine [Flow] delivery of low-frequency UI events.
 */
class DisplayInputClient : AutoCloseable {
    private val native = NativeDisplayClient()
    private val closed = AtomicBoolean(false)

    /**
     * Cold [Flow] draining low-frequency UI events from the native `ALooper` engine on
     * [Dispatchers.IO]. Cancelling collection or calling [close] unblocks the native wait loop.
     */
    fun events(): Flow<DisplayInputEvent> = callbackFlow {
        val reader = launch(Dispatchers.IO) {
            while (isActive && !closed.get()) {
                val next = try {
                    native.waitNextEvent()
                } catch (_: IllegalStateException) {
                    null
                } ?: break
                send(next.toPublic())
            }
            channel.close()
        }
        awaitClose {
            if (!closed.get()) {
                try {
                    native.closeEventStream()
                } catch (_: IllegalStateException) {
                }
            }
            reader.cancel()
        }
    }

    fun setDisplayActive(active: Boolean) = withOpenNative { it.setDisplayActive(active) }

    /**
     * Transfers exclusive ownership of [channel] (`SOCK_SEQPACKET` FD opened via
     * `DisplayControl.openInputChannel`) to the native input engine.
     */
    fun attachInputChannel(channel: ParcelFileDescriptor) {
        if (closed.get()) {
            channel.close()
            return
        }
        val fd = channel.detachFd()
        if (fd < 0) return
        try {
            native.attachInputChannel(fd)
        } catch (error: IllegalStateException) {
            // Native handle was closed concurrently before entering Rust; close the detached fd.
            ParcelFileDescriptor.adoptFd(fd).close()
            if (!closed.get()) throw error
        }
    }

    fun detachInputChannel() = withOpenNative { it.detachInputChannel() }

    fun setViewMetrics(width: Int, height: Int, density: Float) =
        withOpenNative { it.setViewMetrics(width, height, density) }

    fun setTouchMode(mode: TouchMode) = withOpenNative { it.setTouchMode(mode.toNative()) }

    fun setSensitivity(sensitivity: Float) = withOpenNative { it.setSensitivity(sensitivity) }

    fun setNaturalScroll(enabled: Boolean) = withOpenNative { it.setNaturalScroll(enabled) }

    fun setMultitouchLongPress(enabled: Boolean) =
        withOpenNative { it.setMultitouchLongPress(enabled) }

    fun setOneShotRightClick(armed: Boolean) = withOpenNative { it.setOneShotRightClick(armed) }

    fun setViewportZoom(zoom: Float) = withOpenNative { it.setViewportZoom(zoom) }

    fun resetViewport() = withOpenNative { it.resetViewport() }

    fun updateImeViewport(
        occludedBottomPx: Int,
        cutoutTopPx: Int,
        hasCursorRect: Boolean,
        cursorTop: Float,
        cursorBottom: Float,
        insetsReserved: Boolean,
    ) = withOpenNative {
        it.updateImeViewport(
            occludedBottomPx,
            cutoutTopPx,
            hasCursorRect,
            cursorTop,
            cursorBottom,
            insetsReserved,
        )
    }

    fun sendScroll(deltaVHiRes: Int, deltaHHiRes: Int) =
        withOpenNative { it.sendScroll(deltaVHiRes, deltaHHiRes) }

    fun setVirtualMouseButton(evdevButton: Int, pressed: Boolean) =
        withOpenNative { it.setVirtualMouseButton(evdevButton, pressed) }

    fun setDragLock(locked: Boolean) = withOpenNative { it.setDragLock(locked) }

    fun toggleDragLock(): Boolean = withOpenNativeResult(false) { it.toggleDragLock() }

    fun sendKeyTap(evdevCode: Int) = withOpenNative { it.sendKeyTap(evdevCode) }

    fun sendKeyCombo(evdevCodes: List<Int>) = withOpenNative { it.sendKeyCombo(evdevCodes) }

    fun toggleStickyModifier(evdevCode: Int): Boolean =
        withOpenNativeResult(false) { it.toggleStickyModifier(evdevCode) }

    fun sendAsciiText(text: String) = withOpenNative { it.sendAsciiText(text) }

    fun setGuestImeState(active: Boolean, contentPurpose: Int) =
        withOpenNative { it.setGuestImeState(active, contentPurpose) }

    fun showSoftKeyboard() = withOpenNative { it.showSoftKeyboard() }

    fun hideSoftKeyboard() = withOpenNative { it.hideSoftKeyboard() }

    fun releaseAll() = withOpenNative { it.releaseAll() }

    fun currentSafeInsets(): SafeInsets =
        withOpenNativeResult(SafeInsets()) { it.currentSafeInsets().toPublic() }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        native.setDisplayActive(false)
        native.detachInputChannel()
        native.closeEventStream()
        native.close()
    }

    private inline fun withOpenNative(block: (NativeDisplayClient) -> Unit) {
        if (closed.get()) return
        try {
            block(native)
        } catch (error: IllegalStateException) {
            if (!closed.get()) throw error
        }
    }

    private inline fun <T> withOpenNativeResult(
        fallback: T,
        block: (NativeDisplayClient) -> T,
    ): T {
        if (closed.get()) return fallback
        return try {
            block(native)
        } catch (error: IllegalStateException) {
            if (closed.get()) fallback else throw error
        }
    }

    internal companion object {
        internal fun TouchMode.toNative(): NativeTouchMode = when (this) {
            TouchMode.TOUCHPAD -> NativeTouchMode.TOUCHPAD
            TouchMode.TOUCH_POINTER -> NativeTouchMode.TOUCH_POINTER
            TouchMode.MULTITOUCH -> NativeTouchMode.MULTITOUCH
        }

        internal fun NativeGestureFeedback.toPublic(): GestureFeedback = when (this) {
            NativeGestureFeedback.RIGHT_CLICK -> GestureFeedback.RIGHT_CLICK
            NativeGestureFeedback.DRAG_LOCK_ON -> GestureFeedback.DRAG_LOCK_ON
            NativeGestureFeedback.DRAG_LOCK_OFF -> GestureFeedback.DRAG_LOCK_OFF
            NativeGestureFeedback.THREE_FINGER_ACTION -> GestureFeedback.THREE_FINGER_ACTION
        }

        internal fun NativeTouchVisual.toPublic(): TouchVisual = when (this) {
            NativeTouchVisual.TAP -> TouchVisual.TAP
            NativeTouchVisual.RIGHT_CLICK -> TouchVisual.RIGHT_CLICK
            NativeTouchVisual.LONG_PRESS_START -> TouchVisual.LONG_PRESS_START
            NativeTouchVisual.LONG_PRESS_CANCEL -> TouchVisual.LONG_PRESS_CANCEL
        }

        internal fun NativeSafeInsets.toPublic(): SafeInsets = SafeInsets(
            top = top,
            bottom = bottom,
            left = left,
            right = right,
        )

        internal fun NativeEvent.toPublic(): DisplayInputEvent = when (this) {
            is NativeEvent.ViewportChanged ->
                DisplayInputEvent.ViewportChanged(zoom = zoom, panX = panX, panY = panY)

            NativeEvent.ThreeFingerTap -> DisplayInputEvent.ThreeFingerTap

            is NativeEvent.GestureFeedback ->
                DisplayInputEvent.Gesture(feedback = feedback.toPublic())

            is NativeEvent.TouchVisual ->
                DisplayInputEvent.Visual(kind = kind.toPublic(), x = x, y = y)

            is NativeEvent.DragLockChanged -> DisplayInputEvent.DragLockChanged(locked = locked)

            is NativeEvent.StickyModifiersChanged ->
                DisplayInputEvent.StickyModifiersChanged(codes = codes.toSet())

            is NativeEvent.OneShotRightClickChanged ->
                DisplayInputEvent.OneShotRightClickChanged(armed = armed)

            is NativeEvent.SafeInsetsChanged ->
                DisplayInputEvent.SafeInsetsChanged(insets = insets.toPublic())

            is NativeEvent.SoftKeyboardVisibilityChanged ->
                DisplayInputEvent.SoftKeyboardVisibilityChanged(visible = visible)
        }
    }
}

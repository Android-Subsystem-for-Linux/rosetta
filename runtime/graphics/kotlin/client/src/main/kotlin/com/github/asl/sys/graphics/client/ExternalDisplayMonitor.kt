package com.github.asl.sys.graphics.client

import android.hardware.display.DisplayManager
import android.os.Handler
import android.os.Looper
import android.view.Display
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/**
 * Activity-scoped external display tracker backed by [DisplayManager.DisplayListener].
 *
 * Evaluates display eligibility/ranking and desktop-mode auto-yield via [ExternalDisplayPolicy],
 * maintains Dashboard plug-in banner state, and arms background `PENDING_AUTO` projection until
 * the Activity resumes.
 */
internal class ExternalDisplayMonitor(private val activity: DisplayActivity) :
    DisplayClient.ExternalDisplayObserver {
    internal interface ProjectionListener {
        fun onAutoProjectRequested(display: Display)

        fun onExternalDisplayChanged(display: Display)

        fun onExternalDisplayRemoved(displayId: Int)

        fun onYieldedToDesktop()
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private val displayManager = activity.getSystemService(DisplayManager::class.java)

    private val _state = MutableStateFlow(DisplayClient.ExternalDisplaySnapshot())
    override val state: StateFlow<DisplayClient.ExternalDisplaySnapshot> = _state.asStateFlow()

    override var externalDisplayMode: DisplayClient.ExternalDisplayMode =
        DisplayClient.ExternalDisplayMode.AUTO
        set(value) {
            if (field == value) return
            field = value
            refresh()
            if (_state.value.isYieldedToDesktop && _state.value.isProjecting) {
                projectionListener?.onYieldedToDesktop()
            }
        }

    override var autoProject: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            if (!value) {
                _state.update { it.copy(pendingAutoProject = false) }
            }
        }

    private val displayChangeListeners = CopyOnWriteArrayList<(Int) -> Unit>()
    private var projectionListener: ProjectionListener? = null
    private var isResumed =
        activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)
    private var listenerRegistered = false
    private var configHandle: AutoCloseable? = null
    private var closed = false

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) {
            handleDisplaysChanged(addedDisplayId = displayId)
        }

        override fun onDisplayChanged(displayId: Int) {
            refresh()
            val activeId = _state.value.activeDisplay?.displayId
            if (activeId == displayId) {
                if (_state.value.isYieldedToDesktop) {
                    projectionListener?.onYieldedToDesktop()
                } else {
                    val live = resolveDisplay(displayId)
                    if (live != null) {
                        projectionListener?.onExternalDisplayChanged(live)
                    } else {
                        projectionListener?.onExternalDisplayRemoved(displayId)
                    }
                }
            }
            for (listener in displayChangeListeners) {
                listener(displayId)
            }
        }

        override fun onDisplayRemoved(displayId: Int) {
            val activeId = _state.value.activeDisplay?.displayId
            refresh()
            if (activeId == displayId) {
                projectionListener?.onExternalDisplayRemoved(displayId)
            }
        }
    }

    private val lifecycleObserver = object : DefaultLifecycleObserver {
        override fun onResume(owner: LifecycleOwner) {
            isResumed = true
            refresh()
            dispatchPendingAutoProjectIfAttached()
        }

        override fun onPause(owner: LifecycleOwner) {
            isResumed = false
        }

        override fun onDestroy(owner: LifecycleOwner) = close()
    }

    init {
        activity.lifecycle.addObserver(lifecycleObserver)
        configHandle = activity.addOnConfigurationChangedListener {
            refresh()
            if (_state.value.isYieldedToDesktop && _state.value.isProjecting) {
                projectionListener?.onYieldedToDesktop()
            }
        }
        if (displayManager != null) {
            displayManager.registerDisplayListener(displayListener, mainHandler)
            listenerRegistered = true
        }
        refresh()
    }

    override fun refresh() {
        if (closed) return
        val signals = ExternalDisplayPolicy.collectDesktopSignals(activity)
        val yielded = ExternalDisplayPolicy.shouldYieldToSystemDesktop(externalDisplayMode, signals)
        val presentationDisplays = displayManager
            ?.getDisplays(DisplayManager.DISPLAY_CATEGORY_PRESENTATION)
            .orEmpty()
        val candidates = if (presentationDisplays.isEmpty()) {
            emptyList()
        } else {
            val builtInIds = ExternalDisplayPolicy.builtInDisplayIds(activity)
            presentationDisplays.map { ExternalDisplayPolicy.toCandidate(it, builtInIds) }
        }
        val best = ExternalDisplayPolicy.selectBestExternalDisplay(
            candidates,
            signals.activityDisplayId,
        )
        val nextInfo = best?.toDisplayInfo()

        _state.update { current ->
            val dismissedId = current.bannerDismissedDisplayId
                ?.takeIf { nextInfo != null && it == nextInfo.displayId }
            val nextPending = current.pendingAutoProject && nextInfo != null && !yielded
            val nextActive = current.activeDisplay?.let { active ->
                candidates.firstOrNull { it.displayId == active.displayId }?.toDisplayInfo()
                    ?: resolveDisplay(active.displayId)?.let(ExternalDisplayPolicy::toDisplayInfo)
            }
            current.copy(
                availableDisplay = nextInfo,
                isYieldedToDesktop = yielded,
                activeDisplay = nextActive,
                isProjecting = current.isProjecting && nextActive != null,
                pendingAutoProject = nextPending,
                bannerDismissedDisplayId = dismissedId,
            )
        }
    }

    override fun dismissBanner() {
        val availableId = _state.value.availableDisplay?.displayId ?: return
        _state.update { it.copy(bannerDismissedDisplayId = availableId) }
    }

    override fun consumePendingAutoProject(): Boolean {
        var consumed = false
        _state.update { current ->
            if (current.pendingAutoProject &&
                current.availableDisplay != null &&
                !current.isYieldedToDesktop
            ) {
                consumed = true
                current.copy(pendingAutoProject = false)
            } else {
                current
            }
        }
        return consumed
    }

    internal fun addOnDisplayChangedListener(listener: (displayId: Int) -> Unit): AutoCloseable {
        displayChangeListeners.add(listener)
        return AutoCloseable { displayChangeListeners.remove(listener) }
    }

    internal fun setProjectionListener(listener: ProjectionListener?) {
        projectionListener = listener
        if (listener != null && isResumed) {
            dispatchPendingAutoProjectIfAttached()
        }
    }

    internal fun setProjectionActive(display: DisplayClient.ExternalDisplayInfo?) {
        _state.update { current ->
            current.copy(
                isProjecting = display != null,
                activeDisplay = display,
                pendingAutoProject = display == null && current.pendingAutoProject,
            )
        }
    }

    internal fun resolveDisplay(displayId: Int): Display? =
        displayManager?.getDisplay(displayId)?.takeIf { it.isValid }

    internal fun currentBestDisplay(): Display? {
        val bestId = _state.value.availableDisplay?.displayId ?: return null
        return resolveDisplay(bestId)
    }

    override fun close() {
        if (closed) return
        closed = true
        projectionListener = null
        displayChangeListeners.clear()
        activity.lifecycle.removeObserver(lifecycleObserver)
        configHandle?.close()
        configHandle = null
        if (listenerRegistered && displayManager != null) {
            displayManager.unregisterDisplayListener(displayListener)
            listenerRegistered = false
        }
    }

    private fun handleDisplaysChanged(addedDisplayId: Int) {
        val previousId = _state.value.availableDisplay?.displayId
        refresh()
        val snap = _state.value
        val available = snap.availableDisplay ?: return
        val newlyConnected =
            available.displayId != previousId || available.displayId == addedDisplayId
        if (!newlyConnected || !autoProject || snap.isYieldedToDesktop || snap.isProjecting) {
            return
        }
        if (isResumed) {
            val live = resolveDisplay(available.displayId)
            val listener = projectionListener
            if (live != null && listener != null) {
                listener.onAutoProjectRequested(live)
            } else {
                _state.update { it.copy(pendingAutoProject = true) }
            }
        } else {
            _state.update { it.copy(pendingAutoProject = true) }
        }
    }

    private fun dispatchPendingAutoProjectIfAttached() {
        val listener = projectionListener ?: return
        val snap = _state.value
        if (!snap.pendingAutoProject || snap.isYieldedToDesktop || snap.isProjecting) return
        val live = currentBestDisplay() ?: return
        if (consumePendingAutoProject()) {
            listener.onAutoProjectRequested(live)
        }
    }
}

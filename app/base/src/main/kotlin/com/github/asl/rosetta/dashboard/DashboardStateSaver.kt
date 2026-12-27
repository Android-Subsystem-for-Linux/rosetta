package com.github.asl.rosetta.dashboard

import android.os.Bundle
import android.os.Handler
import android.webkit.WebView

/** Debounces `WebView.saveState` across SPA navigations and flushes immediately on stop/pause. */
internal class DashboardStateSaver(
    private val handler: Handler,
    private val debounceMs: Long,
    private val activeView: () -> WebView?,
    private val canSave: () -> Boolean,
) {
    var savedState: Bundle? = null
    private var dirty = false
    private val saveRunnable = Runnable { flush() }

    fun markDirty() {
        savedState = null
        dirty = true
        schedule()
    }

    fun schedule() {
        handler.removeCallbacks(saveRunnable)
        if (dirty && canSave() && activeView() != null) {
            handler.postDelayed(saveRunnable, debounceMs)
        }
    }

    fun cancel() {
        handler.removeCallbacks(saveRunnable)
        dirty = false
    }

    fun flush() {
        handler.removeCallbacks(saveRunnable)
        if (!dirty || !canSave()) return
        val current = activeView() ?: return
        dirty = false
        savedState = Bundle().also(current::saveState)
    }
}

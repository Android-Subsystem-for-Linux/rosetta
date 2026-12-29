package com.github.asl.rosetta

import dagger.hilt.android.scopes.ActivityScoped
import java.util.concurrent.CopyOnWriteArrayList
import javax.inject.Inject

/**
 * Activity-scoped dispatcher injected into thin shell Activities (`MainShellActivity` and
 * `DisplayShellActivity`) to forward [ActivityWindowEvents] callbacks to Fragment-scoped listeners.
 */
@ActivityScoped
class ActivityWindowDispatcher @Inject constructor() : ActivityWindowEvents {
    private class Entry(val listener: (Boolean) -> Unit)

    private val topResumedListeners = CopyOnWriteArrayList<Entry>()
    private val windowFocusListeners = CopyOnWriteArrayList<Entry>()

    fun dispatchTopResumedChanged(isTopResumedActivity: Boolean) {
        for (entry in topResumedListeners) {
            entry.listener(isTopResumedActivity)
        }
    }

    fun dispatchWindowFocusChanged(hasFocus: Boolean) {
        for (entry in windowFocusListeners) {
            entry.listener(hasFocus)
        }
    }

    override fun addOnTopResumedChangedListener(listener: (Boolean) -> Unit): AutoCloseable {
        val entry = Entry(listener)
        topResumedListeners.add(entry)
        return AutoCloseable { topResumedListeners.remove(entry) }
    }

    override fun addOnWindowFocusChangedListener(listener: (Boolean) -> Unit): AutoCloseable {
        val entry = Entry(listener)
        windowFocusListeners.add(entry)
        return AutoCloseable { windowFocusListeners.remove(entry) }
    }
}

package com.github.asl.rosetta

import androidx.core.util.Consumer
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import dagger.hilt.android.scopes.ActivityScoped
import java.util.IdentityHashMap
import java.util.concurrent.CopyOnWriteArrayList
import javax.inject.Inject

/**
 * Activity-scoped dispatcher injected into thin shell Activities (`MainShellActivity` and
 * `DisplayShellActivity`) to forward [ActivityWindowEvents] callbacks to listeners.
 */
@ActivityScoped
class ActivityWindowDispatcher @Inject constructor() : ActivityWindowEvents {
    private class LifecycleContainer(
        private val lifecycle: Lifecycle,
        private val observer: LifecycleEventObserver,
    ) {
        init {
            lifecycle.addObserver(observer)
        }

        fun clearObservers() {
            lifecycle.removeObserver(observer)
        }
    }

    private class ListenerRegistry {
        private val listeners = CopyOnWriteArrayList<Consumer<Boolean>>()
        private val lifecycleContainers = IdentityHashMap<Consumer<Boolean>, LifecycleContainer>()

        fun add(listener: Consumer<Boolean>) {
            lifecycleContainers.remove(listener)?.clearObservers()
            if (listeners.none { it === listener }) {
                listeners.add(listener)
            }
        }

        fun add(owner: LifecycleOwner, listener: Consumer<Boolean>) {
            val lifecycle = owner.lifecycle
            if (lifecycle.currentState == Lifecycle.State.DESTROYED) return
            remove(listener)
            listeners.add(listener)
            val observer = LifecycleEventObserver { _, event ->
                if (event == Lifecycle.Event.ON_DESTROY) {
                    remove(listener)
                }
            }
            lifecycleContainers[listener] = LifecycleContainer(lifecycle, observer)
        }

        fun remove(listener: Consumer<Boolean>) {
            listeners.removeIf { it === listener }
            lifecycleContainers.remove(listener)?.clearObservers()
        }

        fun dispatch(value: Boolean) {
            for (listener in listeners) {
                listener.accept(value)
            }
        }
    }

    private val topResumed = ListenerRegistry()
    private val windowFocus = ListenerRegistry()

    fun dispatchTopResumedChanged(isTopResumedActivity: Boolean) {
        topResumed.dispatch(isTopResumedActivity)
    }

    fun dispatchWindowFocusChanged(hasFocus: Boolean) {
        windowFocus.dispatch(hasFocus)
    }

    override fun addOnTopResumedChangedListener(listener: Consumer<Boolean>) {
        topResumed.add(listener)
    }

    override fun addOnTopResumedChangedListener(
        owner: LifecycleOwner,
        listener: Consumer<Boolean>,
    ) {
        topResumed.add(owner, listener)
    }

    override fun removeOnTopResumedChangedListener(listener: Consumer<Boolean>) {
        topResumed.remove(listener)
    }

    override fun addOnWindowFocusChangedListener(listener: Consumer<Boolean>) {
        windowFocus.add(listener)
    }

    override fun addOnWindowFocusChangedListener(
        owner: LifecycleOwner,
        listener: Consumer<Boolean>,
    ) {
        windowFocus.add(owner, listener)
    }

    override fun removeOnWindowFocusChangedListener(listener: Consumer<Boolean>) {
        windowFocus.remove(listener)
    }
}

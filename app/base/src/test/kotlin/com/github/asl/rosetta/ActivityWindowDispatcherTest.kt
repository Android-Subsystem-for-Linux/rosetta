package com.github.asl.rosetta

import androidx.core.util.Consumer
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import org.junit.Assert.assertEquals
import org.junit.Test

class ActivityWindowDispatcherTest {
    private class TestLifecycleOwner : LifecycleOwner {
        val registry: LifecycleRegistry = LifecycleRegistry.createUnsafe(this)

        override val lifecycle: Lifecycle get() = registry
    }

    @Test
    fun topResumedListenersDispatchAndRemoveCleanly() {
        val dispatcher = ActivityWindowDispatcher()
        val first = mutableListOf<Boolean>()
        val second = mutableListOf<Boolean>()

        val listener1 = Consumer<Boolean> { first.add(it) }
        val listener2 = Consumer<Boolean> { second.add(it) }
        dispatcher.addOnTopResumedChangedListener(listener1)
        dispatcher.addOnTopResumedChangedListener(listener1)
        dispatcher.addOnTopResumedChangedListener(listener2)

        dispatcher.dispatchTopResumedChanged(true)
        dispatcher.removeOnTopResumedChangedListener(listener1)
        dispatcher.removeOnTopResumedChangedListener(listener1)
        dispatcher.dispatchTopResumedChanged(false)
        dispatcher.removeOnTopResumedChangedListener(listener2)
        dispatcher.dispatchTopResumedChanged(true)

        assertEquals(listOf(true), first)
        assertEquals(listOf(true, false), second)
    }

    @Test
    fun lifecycleBoundListenersUnregisterOnDestroyAndIgnoreDestroyedOwners() {
        val dispatcher = ActivityWindowDispatcher()
        val owner = TestLifecycleOwner()
        owner.registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)

        val focusSeen = mutableListOf<Boolean>()
        val topResumedSeen = mutableListOf<Boolean>()
        val topResumedListener = Consumer<Boolean> { topResumedSeen.add(it) }

        dispatcher.addOnWindowFocusChangedListener(owner) { focusSeen.add(it) }
        dispatcher.addOnTopResumedChangedListener(owner, topResumedListener)
        assertEquals(2, owner.registry.observerCount)

        dispatcher.dispatchWindowFocusChanged(true)
        dispatcher.dispatchTopResumedChanged(true)

        // Manual removal before ON_DESTROY clears both the listener and its lifecycle observer.
        dispatcher.removeOnTopResumedChangedListener(topResumedListener)
        assertEquals(1, owner.registry.observerCount)
        dispatcher.dispatchTopResumedChanged(false)

        // ON_DESTROY automatically unregisters remaining lifecycle-bound listeners.
        owner.registry.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        assertEquals(0, owner.registry.observerCount)
        dispatcher.dispatchWindowFocusChanged(false)

        // Registering against an already-DESTROYED owner is a no-op.
        dispatcher.addOnWindowFocusChangedListener(owner) { focusSeen.add(it) }
        dispatcher.addOnTopResumedChangedListener(owner, topResumedListener)
        assertEquals(0, owner.registry.observerCount)
        dispatcher.dispatchWindowFocusChanged(true)
        dispatcher.dispatchTopResumedChanged(true)

        assertEquals(listOf(true), focusSeen)
        assertEquals(listOf(true), topResumedSeen)
    }

    @Test
    fun windowFocusListenersAllowRemovalDuringDispatch() {
        val dispatcher = ActivityWindowDispatcher()
        val seen = mutableListOf<String>()

        val selfRemoving = object : Consumer<Boolean> {
            override fun accept(value: Boolean) {
                seen += "self:$value"
                dispatcher.removeOnWindowFocusChangedListener(this)
            }
        }
        val other = Consumer<Boolean> { hasFocus ->
            seen += "other:$hasFocus"
        }

        dispatcher.addOnWindowFocusChangedListener(selfRemoving)
        dispatcher.addOnWindowFocusChangedListener(other)

        dispatcher.dispatchWindowFocusChanged(true)
        dispatcher.dispatchWindowFocusChanged(false)
        dispatcher.removeOnWindowFocusChangedListener(other)

        assertEquals(listOf("self:true", "other:true", "other:false"), seen)
    }
}

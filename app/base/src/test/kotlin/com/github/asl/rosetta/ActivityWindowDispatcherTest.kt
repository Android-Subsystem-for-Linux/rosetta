package com.github.asl.rosetta

import org.junit.Assert.assertEquals
import org.junit.Test

class ActivityWindowDispatcherTest {
    @Test
    fun topResumedListenersDispatchAndUnsubscribeCleanly() {
        val dispatcher = ActivityWindowDispatcher()
        val first = mutableListOf<Boolean>()
        val second = mutableListOf<Boolean>()

        val handle1 = dispatcher.addOnTopResumedChangedListener(first::add)
        val handle2 = dispatcher.addOnTopResumedChangedListener(second::add)

        dispatcher.dispatchTopResumedChanged(true)
        handle1.close()
        handle1.close()
        dispatcher.dispatchTopResumedChanged(false)
        handle2.close()
        dispatcher.dispatchTopResumedChanged(true)

        assertEquals(listOf(true), first)
        assertEquals(listOf(true, false), second)
    }

    @Test
    fun windowFocusListenersAllowRemovalDuringDispatch() {
        val dispatcher = ActivityWindowDispatcher()
        val seen = mutableListOf<String>()

        var handle: AutoCloseable? = null
        handle = dispatcher.addOnWindowFocusChangedListener { hasFocus ->
            seen += "self:$hasFocus"
            handle?.close()
        }
        val other = dispatcher.addOnWindowFocusChangedListener { hasFocus ->
            seen += "other:$hasFocus"
        }

        dispatcher.dispatchWindowFocusChanged(true)
        dispatcher.dispatchWindowFocusChanged(false)
        other.close()

        assertEquals(listOf("self:true", "other:true", "other:false"), seen)
    }
}

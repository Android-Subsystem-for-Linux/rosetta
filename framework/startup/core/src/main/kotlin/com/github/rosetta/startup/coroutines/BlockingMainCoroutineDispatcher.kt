package com.github.rosetta.startup.coroutines

import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Delay
import kotlinx.coroutines.InternalCoroutinesApi
import kotlinx.coroutines.MainCoroutineDispatcher
import kotlinx.coroutines.Runnable

/**
 * A [MainCoroutineDispatcher] backed by `runBlocking`'s `BlockingEventLoop` running on the main
 * thread. Routes `Dispatchers.Main` and `Dispatchers.Main.immediate` onto `runBlocking`'s event
 * loop so synchronous main-thread startup never deadlocks waiting for a blocked Main Looper.
 */
@OptIn(InternalCoroutinesApi::class)
internal class BlockingMainCoroutineDispatcher<T>(
    private val dispatcher: T,
    private val isMainThread: () -> Boolean,
    private val invokeImmediately: Boolean = false,
) : MainCoroutineDispatcher(),
    Delay by dispatcher
    where T : CoroutineDispatcher, T : Delay {
    override val immediate: MainCoroutineDispatcher = if (invokeImmediately) {
        this
    } else {
        BlockingMainCoroutineDispatcher(
            dispatcher = dispatcher,
            isMainThread = isMainThread,
            invokeImmediately = true,
        )
    }

    override fun isDispatchNeeded(context: CoroutineContext): Boolean =
        !invokeImmediately || !isMainThread()

    override fun dispatch(context: CoroutineContext, block: Runnable) {
        dispatcher.dispatch(context, block)
    }

    override fun toString(): String =
        "BlockingMainCoroutineDispatcher(immediate=$invokeImmediately, delegate=$dispatcher)"

    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is BlockingMainCoroutineDispatcher<*>) return false
        return invokeImmediately == other.invokeImmediately && dispatcher == other.dispatcher
    }

    override fun hashCode(): Int {
        var result = invokeImmediately.hashCode()
        result = 31 * result + dispatcher.hashCode()
        return result
    }

    companion object {
        fun <T> asDelayable(
            dispatcher: CoroutineDispatcher,
        ): T where T : CoroutineDispatcher, T : Delay {
            require(dispatcher is Delay) {
                "Blocking event loop dispatcher '$dispatcher' does not implement Delay"
            }
            @Suppress("UNCHECKED_CAST")
            return dispatcher as T
        }
    }
}

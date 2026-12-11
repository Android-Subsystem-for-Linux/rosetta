package com.github.rosetta.startup.coroutines

import kotlin.coroutines.ContinuationInterceptor
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.MainCoroutineDispatcher

/**
 * Intercepts any [MainCoroutineDispatcher] (`Dispatchers.Main` / `Dispatchers.Main.immediate`)
 * added to a coroutine context during synchronous main-thread startup, redirecting it to
 * [BlockingMainCoroutineDispatcher] to prevent deadlocks.
 */
internal class MainDispatcherInterceptor(
    mainEventLoopDispatcher: CoroutineDispatcher,
    isMainThread: () -> Boolean,
) : AbstractCoroutineContext(),
    CoroutineContext.Element {
    override val key: CoroutineContext.Key<*>
        get() = Key

    internal val main: BlockingMainCoroutineDispatcher = BlockingMainCoroutineDispatcher(
        dispatcher = mainEventLoopDispatcher,
        isMainThread = isMainThread,
        invokeImmediately = false,
    )

    fun intercept(element: ContinuationInterceptor): ContinuationInterceptor {
        if (element is BlockingMainCoroutineDispatcher || element !is MainCoroutineDispatcher) {
            return element
        }
        val isImmediate = runCatching { element.immediate === element }.getOrDefault(false)
        return if (isImmediate) main.immediate else main
    }

    companion object Key : CoroutineContext.Key<MainDispatcherInterceptor>
}

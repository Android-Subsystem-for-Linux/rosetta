package com.github.rosetta.startup.coroutines

import kotlin.coroutines.ContinuationInterceptor
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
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
    ContextElementInterceptor<ContinuationInterceptor> {
    override val key: ContextElementInterceptor.Key<ContinuationInterceptor> =
        ContextElementInterceptor.Key(ContinuationInterceptor)

    internal val main: BlockingMainCoroutineDispatcher<*> = BlockingMainCoroutineDispatcher(
        dispatcher = BlockingMainCoroutineDispatcher.asDelayable(mainEventLoopDispatcher),
        isMainThread = isMainThread,
        invokeImmediately = false,
    )

    override fun intercept(element: ContinuationInterceptor): ContinuationInterceptor {
        if (element is BlockingMainCoroutineDispatcher<*> || element !is MainCoroutineDispatcher) {
            return element
        }
        val isImmediate = runCatching {
            element === Dispatchers.Main.immediate || element.immediate === element
        }.getOrElse {
            runCatching { element.immediate === element }.getOrDefault(false)
        }
        return if (isImmediate) main.immediate else main
    }
}

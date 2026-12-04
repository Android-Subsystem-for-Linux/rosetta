package com.github.rosetta.startup.coroutines

import kotlin.coroutines.CoroutineContext

/**
 * A [CoroutineContext.Element] that intercepts another element identified by [key.target]
 * whenever coroutine contexts are combined via [CoroutineContext.plus].
 */
internal interface ContextElementInterceptor<E : CoroutineContext.Element> :
    CoroutineContext.Element {
    override val key: Key<E>

    fun intercept(element: E): E

    fun intercept(context: CoroutineContext): E? {
        val target = context[key.target] ?: return null
        return intercept(target)
    }

    data class Key<E : CoroutineContext.Element>(val target: CoroutineContext.Key<E>) :
        CoroutineContext.Key<ContextElementInterceptor<E>>
}

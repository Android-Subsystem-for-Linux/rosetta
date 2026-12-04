package com.github.rosetta.startup.coroutines

import kotlin.coroutines.ContinuationInterceptor
import kotlin.coroutines.CoroutineContext
import kotlin.coroutines.EmptyCoroutineContext

/**
 * Base [CoroutineContext] that builds our interceptor-aware [CombinedContext] whenever combined
 * with another context, executing registered [ContextElementInterceptor]s immediately.
 */
internal abstract class AbstractCoroutineContext : CoroutineContext {
    internal fun combine(context: CoroutineContext): CoroutineContext {
        if (context === EmptyCoroutineContext) return this
        return context.fold<CoroutineContext>(this) { acc, element ->
            val removed = acc.minusKey(element.key)
            if (removed === EmptyCoroutineContext) {
                element
            } else {
                // Keep ContinuationInterceptor at the tail for O(1) lookup, matching stdlib.
                val interceptor = removed[ContinuationInterceptor]
                if (interceptor == null) {
                    CombinedContext(removed, element)
                } else {
                    val left = removed.minusKey(ContinuationInterceptor)
                    if (left === EmptyCoroutineContext) {
                        CombinedContext(element, interceptor)
                    } else {
                        CombinedContext(CombinedContext(left, element), interceptor)
                    }
                }
            }
        }
    }

    override fun plus(context: CoroutineContext): CoroutineContext {
        val combined = combine(context)
        return applyInterceptors(combined)
    }

    internal companion object {
        fun applyInterceptors(combined: CoroutineContext): CoroutineContext {
            if (combined !is CombinedContext) return combined
            return combined.fold(combined as CoroutineContext) { acc, element ->
                if (acc is CombinedContext && element is ContextElementInterceptor<*>) {
                    val currentTarget = acc[element.key.target]
                    val intercepted = element.intercept(acc)
                    if (intercepted != null && intercepted !== currentTarget) {
                        acc.combine(intercepted)
                    } else {
                        acc
                    }
                } else {
                    acc
                }
            }
        }
    }
}

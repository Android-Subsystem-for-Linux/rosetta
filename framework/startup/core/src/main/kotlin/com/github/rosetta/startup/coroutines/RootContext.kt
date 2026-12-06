package com.github.rosetta.startup.coroutines

import com.github.rosetta.startup.RunSession
import kotlin.coroutines.CoroutineContext

/**
 * Root context element propagated across all coroutines launched by a startup trigger.
 * Extends [AbstractCoroutineContext] so child contexts inherit our interceptor-aware [CombinedContext].
 */
internal class RootContext(val trigger: String, val runId: Long, val session: RunSession? = null) :
    AbstractCoroutineContext(),
    CoroutineContext.Element {
    override val key: CoroutineContext.Key<*>
        get() = Key

    override fun toString(): String = "RootContext(trigger=$trigger, runId=$runId)"

    companion object Key : CoroutineContext.Key<RootContext>
}

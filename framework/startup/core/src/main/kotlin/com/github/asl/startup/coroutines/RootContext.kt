package com.github.asl.startup.coroutines

import com.github.asl.startup.RunSession
import kotlin.coroutines.AbstractCoroutineContextElement
import kotlin.coroutines.CoroutineContext

/** Root context element propagated across all coroutines launched by a startup trigger. */
internal class RootContext(val trigger: String, val runId: Long, val session: RunSession? = null) :
    AbstractCoroutineContextElement(Key) {
    override fun toString(): String = "RootContext(trigger=$trigger, runId=$runId)"

    companion object Key : CoroutineContext.Key<RootContext>
}

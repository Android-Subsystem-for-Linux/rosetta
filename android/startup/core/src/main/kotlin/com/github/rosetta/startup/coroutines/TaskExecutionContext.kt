package com.github.rosetta.startup.coroutines

import kotlin.coroutines.CoroutineContext

/** CoroutineContext element carrying the name of the currently executing startup task. */
internal data class TaskExecutionContext(val taskName: String) : CoroutineContext.Element {
    override val key: CoroutineContext.Key<*>
        get() = Key

    companion object Key : CoroutineContext.Key<TaskExecutionContext>
}

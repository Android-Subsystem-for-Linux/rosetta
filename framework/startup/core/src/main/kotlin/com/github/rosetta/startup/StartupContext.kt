package com.github.rosetta.startup

import com.github.rosetta.startup.coroutines.RootContext
import com.github.rosetta.startup.coroutines.TaskExecutionContext
import kotlinx.coroutines.currentCoroutineContext

/** Coroutine context queries for code running inside a [StartupEngine] task. */
object StartupContext {
    /**
     * Returns the trigger key that initiated the current startup execution.
     *
     * @throws IllegalStateException if called outside a startup trigger coroutine tree.
     */
    suspend fun triggerKey(): String = checkNotNull(triggerKeyOrNull()) {
        "triggerKey() called outside of a StartupEngine trigger context"
    }

    /** Returns the active trigger key, or `null` outside a startup trigger context. */
    suspend fun triggerKeyOrNull(): String? = currentCoroutineContext()[RootContext]?.trigger

    /** Returns the name of the currently executing startup task, or `null` outside a task. */
    suspend fun currentTaskName(): String? =
        currentCoroutineContext()[TaskExecutionContext]?.taskName
}

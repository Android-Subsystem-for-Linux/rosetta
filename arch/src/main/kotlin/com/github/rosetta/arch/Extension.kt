package com.github.rosetta.arch

import android.content.Context
import kotlinx.coroutines.CoroutineScope

/**
 * A Worker-hosted capability selected by a [Role] and managed by [WorkerService].
 *
 * Each active extension owns a child [CoroutineScope] attached to the Worker's job. The Worker
 * opens selected extensions in order and closes them in reverse order during shutdown.
 */
abstract class Extension<Arguments : Any>(
    protected val arguments: Arguments,
    protected val environment: ExtensionEnvironment,
) {
    protected val context: Context get() = environment.context
    protected val applicationContext: Context get() = context.applicationContext
    protected val scope: CoroutineScope get() = environment.scope

    open suspend fun bound() {}

    abstract suspend fun close()
}

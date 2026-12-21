package com.github.asl.process

import android.os.Parcelable
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/**
 * Base [Trade] for single-session hosted services whose session opens asynchronously in [bound],
 * gates [endpoint] calls on readiness via [awaitSession], reports idleness from the active
 * session, and tears the session down deterministically in [close] even when closing races with
 * [bound].
 */
abstract class ManagedSessionTrade<Arguments : Parcelable, Endpoint : Any>(
    arguments: Arguments,
    environment: EmployeeEnvironment,
) : Trade<Arguments, Endpoint>(arguments, environment) {
    /** Active runtime session owned by a [ManagedSessionTrade]. */
    interface Session {
        val isIdle: Boolean get() = false

        suspend fun close()
    }

    private val ready = CompletableDeferred<Session>()
    private val sessionClosed = AtomicBoolean(false)

    override val retainSelf: Boolean get() = true

    protected open val logTag: String get() = javaClass.simpleName

    protected abstract suspend fun openSession(): Session

    protected suspend fun awaitSession(): Session = ready.await()

    final override suspend fun bound() {
        if (ready.isCancelled) return
        val opened = try {
            openSession()
        } catch (error: Throwable) {
            ready.completeExceptionally(error)
            if (error !is CancellationException) {
                Log.e(logTag, "Failed to start ${javaClass.simpleName}", error)
            }
            throw error
        }
        if (ready.complete(opened)) {
            environment.notifyIdleStateChanged()
        } else if (sessionClosed.compareAndSet(false, true)) {
            withContext(NonCancellable) { opened.close() }
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    final override val isIdle: Boolean
        get() = !sessionClosed.get() &&
            ready.isCompleted &&
            ready.getCompletionExceptionOrNull() == null &&
            ready.getCompleted().isIdle

    @OptIn(ExperimentalCoroutinesApi::class)
    final override suspend fun close() = withContext(NonCancellable) {
        ready.cancel()
        if (
            ready.isCompleted &&
            ready.getCompletionExceptionOrNull() == null &&
            sessionClosed.compareAndSet(false, true)
        ) {
            ready.getCompleted().close()
        }
    }
}

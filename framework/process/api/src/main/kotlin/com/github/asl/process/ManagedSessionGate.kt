package com.github.asl.process

import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/**
 * Pure Kotlin session lifecycle gate shared by [ManagedSessionService] so open/close races stay
 * deterministically testable on the JVM without Android `Service` scaffolding.
 */
internal class ManagedSessionGate(
    private val logTag: String,
    private val ownerName: String,
    private val onOpened: () -> Unit,
) {
    private val ready = CompletableDeferred<ManagedSessionService.Session>()
    private val sessionClosed = AtomicBoolean(false)

    suspend fun open(factory: suspend () -> ManagedSessionService.Session) {
        if (ready.isCancelled) return
        val opened = try {
            factory()
        } catch (error: Throwable) {
            ready.completeExceptionally(error)
            if (error !is CancellationException) {
                Log.e(logTag, "Failed to start $ownerName", error)
            }
            throw error
        }
        if (ready.complete(opened)) {
            onOpened()
        } else if (sessionClosed.compareAndSet(false, true)) {
            withContext(NonCancellable) { opened.close() }
        }
    }

    suspend fun await(): ManagedSessionService.Session = ready.await()

    @OptIn(ExperimentalCoroutinesApi::class)
    val isIdle: Boolean
        get() = !sessionClosed.get() &&
            ready.isCompleted &&
            ready.getCompletionExceptionOrNull() == null &&
            ready.getCompleted().isIdle

    @OptIn(ExperimentalCoroutinesApi::class)
    suspend fun close() = withContext(NonCancellable) {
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

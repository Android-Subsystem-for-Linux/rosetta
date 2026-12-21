package com.github.asl.process

import android.os.Binder
import android.os.IBinder
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Employee-side managed proxy to [EmployeeHost]. Coordinates early `bound()` callers awaiting the
 * first [onHostAttached], replays active [ForegroundLease] entries automatically after a Boss
 * restart, and releases every remaining lease during Employee shutdown.
 */
internal class EmployeeHostBridge(private val tokenFactory: () -> IBinder = { Binder() }) {
    private class ManagedLease(
        val token: IBinder,
        override val typeMask: Int,
        val onRevoked: (() -> Unit)?,
        private val releaseFn: suspend (ManagedLease) -> Unit,
    ) : ForegroundLease {
        private val released = AtomicBoolean(false)

        override suspend fun release() {
            if (!released.compareAndSet(false, true)) return
            releaseFn(this)
        }

        fun markRevoked(): Boolean = released.compareAndSet(false, true)
    }

    private sealed interface AcquireDecision {
        data class Granted(val lease: ManagedLease) : AcquireDecision

        data object Denied : AcquireDecision

        data class Closed(val releaseOld: Boolean) : AcquireDecision

        data class Retry(val nextHost: EmployeeHost, val nextGen: Long, val releaseOld: Boolean) :
            AcquireDecision
    }

    private sealed interface ReplayAction {
        data object Keep : ReplayAction

        data object Revoke : ReplayAction

        data class ReleaseIfReplayed(val replayed: Boolean) : ReplayAction
    }

    private val hostReady = CompletableDeferred<EmployeeHost>()
    private val leaseMutex = Mutex()
    private val activeLeases = LinkedHashSet<ManagedLease>()
    private var currentHost: EmployeeHost? = null
    private var hostGeneration = 0L
    private var closed = false

    suspend fun acquireForegroundService(
        typeMask: Int,
        onRevoked: (() -> Unit)? = null,
    ): ForegroundLease? {
        require(typeMask != 0) { "Foreground service typeMask must be non-zero" }
        val token = tokenFactory()
        var target = awaitHostSnapshot() ?: return null

        while (true) {
            val (targetHost, targetGen) = target
            val granted = try {
                targetHost.acquireForegroundService(token, typeMask)
            } catch (cancel: CancellationException) {
                releaseTokenBestEffort(targetHost, token, typeMask)
                throw cancel
            } catch (error: Throwable) {
                Log.w(TAG, "acquireForegroundService(0x${typeMask.toString(16)}) failed", error)
                false
            }

            when (val decision = commitAcquire(targetGen, granted, token, typeMask, onRevoked)) {
                is AcquireDecision.Closed -> {
                    if (decision.releaseOld) releaseTokenBestEffort(targetHost, token, typeMask)
                    return null
                }

                AcquireDecision.Denied -> return null

                is AcquireDecision.Granted -> {
                    if (!currentCoroutineContext().isActive) {
                        decision.lease.release()
                        currentCoroutineContext().ensureActive()
                    }
                    return decision.lease
                }

                is AcquireDecision.Retry -> {
                    if (decision.releaseOld) releaseTokenBestEffort(targetHost, token, typeMask)
                    currentCoroutineContext().ensureActive()
                    target = decision.nextHost to decision.nextGen
                }
            }
        }
    }

    suspend fun onHostAttached(newHost: EmployeeHost) {
        val (gen, toReplay) = leaseMutex.withLock {
            if (closed) return
            val nextGen = ++hostGeneration
            currentHost = newHost
            hostReady.complete(newHost)
            nextGen to activeLeases.toList()
        }
        for (lease in toReplay) {
            val stillRelevant = leaseMutex.withLock {
                !closed && hostGeneration == gen && lease in activeLeases
            }
            if (!stillRelevant) continue

            val replayed = try {
                newHost.acquireForegroundService(lease.token, lease.typeMask)
            } catch (cancel: CancellationException) {
                releaseTokenBestEffort(newHost, lease.token, lease.typeMask)
                throw cancel
            } catch (error: Throwable) {
                Log.w(
                    TAG,
                    "Replaying FGS lease 0x${lease.typeMask.toString(16)} after Boss restart failed",
                    error,
                )
                false
            }

            when (val action = settleReplay(gen, lease, replayed)) {
                ReplayAction.Keep -> Unit

                ReplayAction.Revoke -> {
                    if (lease.markRevoked()) {
                        lease.onRevoked?.invoke()
                    }
                }

                is ReplayAction.ReleaseIfReplayed -> {
                    if (action.replayed) {
                        releaseTokenBestEffort(newHost, lease.token, lease.typeMask)
                    }
                }
            }
        }
    }

    suspend fun releaseAll() {
        val (host, remaining) = withContext(NonCancellable) {
            leaseMutex.withLock {
                closed = true
                hostReady.cancel()
                currentHost to activeLeases.toList().also { activeLeases.clear() }
            }
        }
        if (host == null) return
        withContext(NonCancellable) {
            for (lease in remaining) {
                lease.markRevoked()
                releaseTokenBestEffort(host, lease.token, lease.typeMask)
            }
        }
    }

    private suspend fun awaitHostSnapshot(): Pair<EmployeeHost, Long>? {
        while (true) {
            val snapshot = leaseMutex.withLock {
                if (closed) return null
                currentHost?.let { it to hostGeneration }
            }
            if (snapshot != null) return snapshot
            try {
                hostReady.await()
            } catch (cancel: CancellationException) {
                if (currentCoroutineContext().isActive) return null
                throw cancel
            }
        }
    }

    private suspend fun commitAcquire(
        targetGen: Long,
        granted: Boolean,
        token: IBinder,
        typeMask: Int,
        onRevoked: (() -> Unit)?,
    ): AcquireDecision = withContext(NonCancellable) {
        leaseMutex.withLock {
            when {
                closed -> AcquireDecision.Closed(granted)

                hostGeneration != targetGen -> AcquireDecision.Retry(
                    nextHost = checkNotNull(currentHost),
                    nextGen = hostGeneration,
                    releaseOld = granted,
                )

                !granted -> AcquireDecision.Denied

                else -> {
                    val lease = ManagedLease(token, typeMask, onRevoked, ::releaseLease)
                    activeLeases += lease
                    AcquireDecision.Granted(lease)
                }
            }
        }
    }

    private suspend fun settleReplay(
        gen: Long,
        lease: ManagedLease,
        replayed: Boolean,
    ): ReplayAction = withContext(NonCancellable) {
        leaseMutex.withLock {
            when {
                closed || hostGeneration != gen || lease !in activeLeases ->
                    ReplayAction.ReleaseIfReplayed(replayed)

                replayed -> ReplayAction.Keep

                else -> {
                    activeLeases.remove(lease)
                    ReplayAction.Revoke
                }
            }
        }
    }

    private suspend fun releaseLease(lease: ManagedLease) {
        val host = withContext(NonCancellable) {
            leaseMutex.withLock {
                if (!activeLeases.remove(lease)) null else currentHost
            }
        } ?: return
        releaseTokenBestEffort(host, lease.token, lease.typeMask)
    }

    private suspend fun releaseTokenBestEffort(host: EmployeeHost, token: IBinder, typeMask: Int) {
        withContext(NonCancellable) {
            runCatching { host.releaseForegroundService(token) }
                .onFailure { error ->
                    Log.w(
                        TAG,
                        "releaseForegroundService(0x${typeMask.toString(16)}) failed",
                        error,
                    )
                }
        }
    }

    private companion object {
        const val TAG = "EmployeeHostBridge"
    }
}

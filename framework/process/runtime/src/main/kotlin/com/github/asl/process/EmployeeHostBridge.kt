package com.github.asl.process

import android.os.Binder
import android.os.IBinder
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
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

    private val hostReady = CompletableDeferred<EmployeeHost>()
    private val leaseMutex = Mutex()
    private val activeLeases = LinkedHashSet<ManagedLease>()

    @Volatile
    private var currentHost: EmployeeHost? = null

    suspend fun acquireForegroundService(
        typeMask: Int,
        onRevoked: (() -> Unit)? = null,
    ): ForegroundLease? {
        require(typeMask != 0) { "Foreground service typeMask must be non-zero" }
        val host = currentHost ?: hostReady.await()
        val token = tokenFactory()
        val granted = try {
            host.acquireForegroundService(token, typeMask)
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (error: Throwable) {
            Log.w(TAG, "acquireForegroundService(0x${typeMask.toString(16)}) failed", error)
            false
        }
        if (!granted) return null

        val lease = ManagedLease(token, typeMask, onRevoked, ::releaseLease)
        var replayHost: EmployeeHost? = null
        leaseMutex.withLock {
            activeLeases += lease
            val latest = currentHost
            if (latest != null && latest !== host) {
                replayHost = latest
            }
        }
        val switched = replayHost
        if (switched != null) {
            val replayed = try {
                switched.acquireForegroundService(token, typeMask)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Throwable) {
                false
            }
            if (!replayed) {
                leaseMutex.withLock { activeLeases.remove(lease) }
                lease.markRevoked()
                return null
            }
        }
        return lease
    }

    suspend fun onHostAttached(newHost: EmployeeHost) {
        val toReplay = leaseMutex.withLock {
            currentHost = newHost
            hostReady.complete(newHost)
            activeLeases.toList()
        }
        for (lease in toReplay) {
            val replayed = try {
                newHost.acquireForegroundService(lease.token, lease.typeMask)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                Log.w(
                    TAG,
                    "Replaying FGS lease 0x${lease.typeMask.toString(16)} after Boss restart failed",
                    error,
                )
                false
            }
            if (!replayed) {
                leaseMutex.withLock { activeLeases.remove(lease) }
                if (lease.markRevoked()) {
                    lease.onRevoked?.invoke()
                }
            }
        }
    }

    suspend fun releaseAll() {
        val remaining = leaseMutex.withLock {
            activeLeases.toList().also { activeLeases.clear() }
        }
        val host = currentHost ?: return
        withContext(NonCancellable) {
            for (lease in remaining) {
                lease.markRevoked()
                runCatching { host.releaseForegroundService(lease.token) }.onFailure {}
            }
        }
    }

    private suspend fun releaseLease(lease: ManagedLease) {
        val removed = leaseMutex.withLock { activeLeases.remove(lease) }
        if (!removed) return
        val host = currentHost ?: return
        withContext(NonCancellable) {
            runCatching { host.releaseForegroundService(lease.token) }
                .onFailure { error ->
                    Log.w(
                        TAG,
                        "releaseForegroundService(0x${lease.typeMask.toString(16)}) failed",
                        error,
                    )
                }
        }
    }

    private companion object {
        const val TAG = "EmployeeHostBridge"
    }
}

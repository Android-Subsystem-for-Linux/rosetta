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
import kotlinx.coroutines.withContext

/**
 * Employee-side managed proxy to [EmployeeHost]. Coordinates early `onStartEmployee()` callers
 * awaiting the first [onHostAttached], replays active [ForegroundLease] entries automatically after
 * a Supervisor restart, and releases every remaining lease during Employee shutdown.
 */
internal class EmployeeHostBridge(private val tokenFactory: () -> IBinder = { Binder() }) {
    private class ManagedLease(
        val token: IBinder,
        val typeMask: Int,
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

    private val lock = Any()
    private val hostReady = CompletableDeferred<EmployeeHost>()
    private val activeLeases = LinkedHashSet<ManagedLease>()
    private var currentHost: EmployeeHost? = null
    private var closed = false

    suspend fun acquireForegroundService(
        typeMask: Int,
        onRevoked: (() -> Unit)? = null,
    ): ForegroundLease? {
        require(typeMask != 0) { "Foreground service typeMask must be non-zero" }
        val host = synchronized(lock) {
            if (closed) return null
            currentHost
        } ?: try {
            hostReady.await()
        } catch (cancel: CancellationException) {
            if (currentCoroutineContext().isActive) return null
            throw cancel
        }

        val token = tokenFactory()
        val granted = try {
            host.acquireForegroundService(token, typeMask)
        } catch (cancel: CancellationException) {
            releaseTokenBestEffort(host, token, typeMask)
            throw cancel
        } catch (error: Throwable) {
            Log.w(TAG, "acquireForegroundService(0x${typeMask.toString(16)}) failed", error)
            false
        }
        if (!granted) return null

        val lease = ManagedLease(token, typeMask, onRevoked, ::releaseLease)
        var replayHost: EmployeeHost? = null
        val wasClosed = synchronized(lock) {
            if (closed) {
                true
            } else {
                activeLeases += lease
                val latest = currentHost
                if (latest != null && latest !== host) {
                    replayHost = latest
                }
                false
            }
        }
        if (wasClosed) {
            releaseTokenBestEffort(host, token, typeMask)
            return null
        }

        val switched = replayHost
        if (switched != null) {
            releaseTokenBestEffort(host, token, typeMask)
            val replayed = try {
                switched.acquireForegroundService(token, typeMask)
            } catch (cancel: CancellationException) {
                synchronized(lock) { activeLeases.remove(lease) }
                lease.markRevoked()
                releaseTokenBestEffort(switched, token, typeMask)
                throw cancel
            } catch (_: Throwable) {
                false
            }
            if (!replayed || synchronized(lock) { closed || lease !in activeLeases }) {
                synchronized(lock) { activeLeases.remove(lease) }
                lease.markRevoked()
                if (replayed) releaseTokenBestEffort(switched, token, typeMask)
                return null
            }
        }

        if (!currentCoroutineContext().isActive) {
            lease.release()
            currentCoroutineContext().ensureActive()
        }
        return lease
    }

    suspend fun onHostAttached(newHost: EmployeeHost) {
        val toReplay = synchronized(lock) {
            if (closed) return
            currentHost = newHost
            hostReady.complete(newHost)
            activeLeases.toList()
        }
        for (lease in toReplay) {
            if (synchronized(lock) { closed || lease !in activeLeases }) continue
            val replayed = try {
                newHost.acquireForegroundService(lease.token, lease.typeMask)
            } catch (cancel: CancellationException) {
                releaseTokenBestEffort(newHost, lease.token, lease.typeMask)
                throw cancel
            } catch (error: Throwable) {
                Log.w(
                    TAG,
                    "Replaying FGS lease 0x${lease.typeMask.toString(16)} after Supervisor " +
                        "restart failed",
                    error,
                )
                false
            }
            if (replayed) {
                if (synchronized(lock) { closed || lease !in activeLeases }) {
                    releaseTokenBestEffort(newHost, lease.token, lease.typeMask)
                }
            } else {
                val removed = synchronized(lock) { activeLeases.remove(lease) }
                if (removed && lease.markRevoked()) {
                    lease.onRevoked?.invoke()
                }
            }
        }
    }

    suspend fun releaseAll() {
        val (host, remaining) = synchronized(lock) {
            closed = true
            hostReady.cancel()
            currentHost to activeLeases.toList().also { activeLeases.clear() }
        }
        if (host == null) return
        for (lease in remaining) {
            lease.markRevoked()
            releaseTokenBestEffort(host, lease.token, lease.typeMask)
        }
    }

    private suspend fun releaseLease(lease: ManagedLease) {
        val host = synchronized(lock) {
            if (!activeLeases.remove(lease)) null else currentHost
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

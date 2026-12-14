package com.github.rosetta.binder

import android.os.Binder
import android.os.DeadObjectException
import android.os.IBinder
import android.os.Parcel
import android.os.RemoteException
import java.io.Closeable
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.suspendCancellableCoroutine

/**
 * Process-wide singleton reply router multiplexing all in-flight `suspend` Binder RPCs onto one
 * [Binder] node, keeping server-side `BinderProxy` counts strictly O(1) per client process.
 */
internal object BinderReplyRouter : Binder() {
    const val DESCRIPTOR: String = "com.github.rosetta.binder.IReplyRouter"
    const val TX_REPLY: Int = FIRST_CALL_TRANSACTION

    private val nextCallId = AtomicLong(1L)
    private val pending = ConcurrentHashMap<Long, PendingCall<*>>()
    private val watchLock = Any()
    private val watches = HashMap<IBinder, TargetWatch>()

    private class PendingCall<T>(
        val target: IBinder,
        private val cont: CancellableContinuation<T>,
        private val readResult: (Parcel) -> T,
    ) {
        fun deliverReply(data: Parcel) {
            val status = data.readInt()
            val outcome = if (status == BinderRpc.STATUS_OK) {
                runCatching { readResult(data) }
            } else {
                Result.failure(BinderRpc.readError(data))
            }
            if (!cont.isActive) {
                (outcome.getOrNull() as? Closeable)?.let {
                    runCatching { it.close() }.onFailure {}
                }
                return
            }
            cont.resumeWith(outcome)
        }

        fun fail(error: Throwable) {
            cont.resumeWith(Result.failure(error))
        }
    }

    private class TargetWatch(val target: IBinder) {
        val callIds = HashSet<Long>()
        val recipient = IBinder.DeathRecipient { onTargetDied(target, this) }
    }

    suspend fun <T> call(
        target: IBinder,
        descriptor: String,
        txCode: Int,
        writeArgs: (Parcel) -> Unit,
        readResult: (Parcel) -> T,
    ): T = suspendCancellableCoroutine { cont ->
        val callId = nextCallId.getAndIncrement()
        val entry = PendingCall(target, cont, readResult)
        pending[callId] = entry

        try {
            registerWatch(target, callId)
        } catch (error: RemoteException) {
            pending.remove(callId, entry)
            cont.resumeWith(Result.failure(error))
            return@suspendCancellableCoroutine
        }

        cont.invokeOnCancellation {
            if (pending.remove(callId, entry)) {
                unregisterWatch(target, callId)
                sendCancel(target, descriptor, callId)
            }
        }

        val data = Parcel.obtain()
        try {
            data.writeInterfaceToken(descriptor)
            data.writeLong(callId)
            data.writeStrongBinder(this)
            writeArgs(data)
            val sent = target.transact(txCode, data, null, FLAG_ONEWAY)
            if (!sent) {
                if (pending.remove(callId, entry)) {
                    unregisterWatch(target, callId)
                    val error = RemoteException("Binder rejected tx=$txCode on $descriptor")
                    cont.resumeWith(Result.failure(error))
                }
            }
        } catch (error: Throwable) {
            if (pending.remove(callId, entry)) {
                unregisterWatch(target, callId)
                cont.resumeWith(Result.failure(error))
            }
            if (error is Error) throw error
        } finally {
            data.recycle()
        }
    }

    override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
        if (code == INTERFACE_TRANSACTION) {
            reply?.writeString(DESCRIPTOR)
            return true
        }
        if (code != TX_REPLY) {
            return super.onTransact(code, data, reply, flags)
        }
        data.enforceInterface(DESCRIPTOR)
        val callId = data.readLong()
        val entry = pending.remove(callId) ?: return true
        unregisterWatch(entry.target, callId)
        // Unparcel synchronously before onTransact returns so FD-bearing replies stay valid.
        entry.deliverReply(data)
        return true
    }

    private fun registerWatch(target: IBinder, callId: Long) {
        synchronized(watchLock) {
            val existing = watches[target]
            if (existing != null) {
                existing.callIds.add(callId)
                return
            }
            val created = TargetWatch(target)
            target.linkToDeath(created.recipient, 0)
            created.callIds.add(callId)
            watches[target] = created
        }
    }

    private fun unregisterWatch(target: IBinder, callId: Long) {
        synchronized(watchLock) {
            val watch = watches[target] ?: return
            watch.callIds.remove(callId)
            if (watch.callIds.isEmpty()) {
                watches.remove(target)
                unlinkQuietly(target, watch.recipient)
            }
        }
    }

    private fun onTargetDied(target: IBinder, watch: TargetWatch) {
        val ids = synchronized(watchLock) {
            if (watches[target] !== watch) return
            watches.remove(target)
            watch.callIds.toList().also { watch.callIds.clear() }
        }
        val error = DeadObjectException()
        for (id in ids) {
            pending.remove(id)?.fail(error)
        }
    }

    private fun sendCancel(target: IBinder, descriptor: String, callId: Long) {
        val data = Parcel.obtain()
        try {
            data.writeInterfaceToken(descriptor)
            data.writeLong(callId)
            target.transact(BinderRpc.TX_CANCEL, data, null, FLAG_ONEWAY)
        } catch (_: RemoteException) {
            // Target already dead; server-side jobs terminate with the process.
        } finally {
            data.recycle()
        }
    }

    private fun unlinkQuietly(target: IBinder, recipient: IBinder.DeathRecipient) {
        try {
            target.unlinkToDeath(recipient, 0)
        } catch (_: NoSuchElementException) {
            // Already unlinked.
        }
    }
}

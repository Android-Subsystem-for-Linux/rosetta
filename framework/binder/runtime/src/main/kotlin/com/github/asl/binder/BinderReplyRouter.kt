package com.github.asl.binder

import android.os.Binder
import android.os.DeadObjectException
import android.os.IBinder
import android.os.Parcel
import android.os.RemoteException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.suspendCancellableCoroutine

private const val REPLY_ROUTER_DESCRIPTOR: String = "com.github.asl.binder.IReplyRouter"

/**
 * Process-wide singleton reply router multiplexing all in-flight `suspend` Binder RPCs onto one
 * [Binder] node, keeping server-side `BinderProxy` counts strictly O(1) per client process.
 */
internal object BinderReplyRouter : Binder(REPLY_ROUTER_DESCRIPTOR) {
    const val DESCRIPTOR: String = REPLY_ROUTER_DESCRIPTOR
    const val TX_REPLY: Int = FIRST_CALL_TRANSACTION

    private const val STATE_PENDING_SEND = 0
    private const val STATE_SENDING = 1
    private const val STATE_SENT = 2
    private const val STATE_CANCELLED = 3

    private val nextCallId = AtomicLong(1L)
    private val pending = ConcurrentHashMap<Long, PendingCall<*>>()
    private val deathTracker = BinderDeathTracker<Long> { ids ->
        val error = DeadObjectException()
        for (id in ids) {
            pending.remove(id)?.fail(error)
        }
    }

    private class PendingCall<T>(
        val target: IBinder,
        private val cont: CancellableContinuation<T>,
        private val readResult: (Parcel) -> T,
    ) {
        val sendState = AtomicInteger(STATE_PENDING_SEND)

        fun deliverReply(data: Parcel) {
            val status = data.readInt()
            val outcome = if (status == BinderRpc.STATUS_OK) {
                runCatching { readResult(data) }
            } else {
                Result.failure(BinderRpc.readError(data))
            }
            completeReply(cont, outcome)
        }

        fun fail(error: Throwable) {
            cont.resumeWith(Result.failure(error))
        }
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
            deathTracker.register(target, callId)
        } catch (error: RemoteException) {
            pending.remove(callId, entry)
            cont.resumeWith(Result.failure(error))
            return@suspendCancellableCoroutine
        }

        cont.invokeOnCancellation {
            if (pending.remove(callId, entry)) {
                deathTracker.unregister(target, callId)
                // Only send TX_CANCEL directly once the request has been queued; otherwise the
                // sender either skips transact (PENDING_SEND) or sends TX_CANCEL right after
                // transact returns (SENDING) so FIFO oneway ordering is preserved.
                if (entry.sendState.getAndSet(STATE_CANCELLED) == STATE_SENT) {
                    sendCancel(target, descriptor, callId)
                }
            }
        }

        val data = Parcel.obtain()
        try {
            data.writeInterfaceToken(descriptor)
            data.writeLong(callId)
            data.writeStrongBinder(this)
            writeArgs(data)
            if (!entry.sendState.compareAndSet(STATE_PENDING_SEND, STATE_SENDING)) {
                return@suspendCancellableCoroutine
            }
            val sent = target.transact(txCode, data, null, FLAG_ONEWAY)
            if (!sent) {
                entry.sendState.set(STATE_CANCELLED)
                if (pending.remove(callId, entry)) {
                    deathTracker.unregister(target, callId)
                    val error = RemoteException("Binder rejected tx=$txCode on $descriptor")
                    cont.resumeWith(Result.failure(error))
                }
            } else if (!entry.sendState.compareAndSet(STATE_SENDING, STATE_SENT)) {
                sendCancel(target, descriptor, callId)
            }
        } catch (error: Throwable) {
            entry.sendState.set(STATE_CANCELLED)
            if (pending.remove(callId, entry)) {
                deathTracker.unregister(target, callId)
                cont.resumeWith(Result.failure(error))
            }
            if (error is Error) throw error
        } finally {
            data.recycle()
        }
    }

    override fun getInterfaceDescriptor(): String = DESCRIPTOR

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
        deathTracker.unregister(entry.target, callId)
        // Unparcel synchronously before onTransact returns so FD-bearing replies stay valid.
        entry.deliverReply(data)
        return true
    }

    internal fun <T> completeReply(cont: CancellableContinuation<T>, outcome: Result<T>) {
        outcome.fold(
            onSuccess = { value ->
                cont.resume(value) { _, leaked, _ -> closeLeakedResource(leaked) }
            },
            onFailure = { error ->
                if (cont.isActive) {
                    cont.resumeWith(Result.failure(error))
                }
            },
        )
    }

    internal fun closeLeakedResource(value: Any?) {
        when (value) {
            is AutoCloseable -> runCatching { value.close() }.onFailure {}
            is Array<*> -> value.forEach(::closeLeakedResource)
            is Iterable<*> -> value.forEach(::closeLeakedResource)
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
}

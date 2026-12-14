package com.github.rosetta.binder

import android.os.Binder
import android.os.IBinder
import android.os.Parcel
import android.os.RemoteException
import android.util.Log
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/**
 * Base class for KSP-generated server [Binder] stubs of `@BinderService` interfaces.
 *
 * Dispatches `suspend` transactions onto [scope] without blocking the Binder thread pool,
 * handles FIFO `oneway` cancellation via [BinderRpc.TX_CANCEL], and cancels active jobs if a
 * client process dies.
 */
abstract class BinderRpcStub(
    private val descriptor: String,
    private val scope: CoroutineScope? = null,
) : Binder(),
    BinderProxy {
    final override val binder: IBinder get() = this

    protected class AsyncHeader internal constructor(
        internal val callId: Long,
        internal val replyBinder: IBinder,
    )

    private data class CallKey(val callerPid: Int, val callId: Long)

    private class ActiveCall(val key: CallKey, val cancelledByClient: AtomicBoolean) {
        lateinit var job: Job
    }

    private class ClientWatch(
        val replyBinder: IBinder,
        val onDied: (IBinder, ClientWatch) -> Unit,
    ) {
        val calls = HashSet<ActiveCall>()
        val recipient = IBinder.DeathRecipient { onDied(replyBinder, this) }
    }

    private val activeCalls = ConcurrentHashMap<CallKey, ActiveCall>()
    private val watchLock = Any()
    private val clientWatches = HashMap<IBinder, ClientWatch>()

    protected abstract fun onMethodTransact(code: Int, data: Parcel, reply: Parcel?): Boolean

    final override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
        if (code == INTERFACE_TRANSACTION) {
            reply?.writeString(descriptor)
            return true
        }
        if (code == BinderRpc.TX_CANCEL) {
            data.enforceInterface(descriptor)
            val key = CallKey(getCallingPid(), data.readLong())
            val active = activeCalls.remove(key)
            if (active != null) {
                active.cancelledByClient.set(true)
                active.job.cancel()
            }
            return true
        }
        return onMethodTransact(code, data, reply) ||
            super.onTransact(code, data, reply, flags)
    }

    protected fun readAsyncHeader(data: Parcel): AsyncHeader = AsyncHeader(
        callId = data.readLong(),
        replyBinder = requireNotNull(data.readStrongBinder()) {
            "Missing reply router IBinder on $descriptor"
        },
    )

    protected fun <T> dispatchAsync(
        header: AsyncHeader,
        writeResult: (Parcel, T) -> Unit,
        block: suspend () -> T,
    ) {
        val callId = header.callId
        val replyBinder = header.replyBinder
        val activeScope = checkNotNull(scope) {
            "BinderRpcStub($descriptor) has no CoroutineScope for suspend methods"
        }
        val key = CallKey(getCallingPid(), callId)
        val cancelledByClient = AtomicBoolean(false)
        val replied = AtomicBoolean(false)
        val entry = ActiveCall(key, cancelledByClient)

        val job = activeScope.launch(start = CoroutineStart.LAZY) {
            try {
                val result = block()
                if (replied.compareAndSet(false, true)) {
                    sendReplyOk(replyBinder, callId, result, cancelledByClient, writeResult)
                }
            } catch (cancel: CancellationException) {
                if (!cancelledByClient.get() && replied.compareAndSet(false, true)) {
                    sendReplyError(replyBinder, callId, cancel)
                }
                throw cancel
            } catch (error: Throwable) {
                if (replied.compareAndSet(false, true)) {
                    sendReplyError(replyBinder, callId, error)
                }
                if (error is Error) throw error
            }
        }
        entry.job = job

        if (job.isCancelled) {
            if (replied.compareAndSet(false, true)) {
                sendReplyError(
                    replyBinder,
                    callId,
                    CancellationException("Service scope cancelled"),
                )
            }
            return
        }
        if (!registerCall(key, replyBinder, entry)) {
            cancelledByClient.set(true)
            job.cancel()
            return
        }
        job.invokeOnCompletion { cause ->
            unregisterCall(key, replyBinder, entry)
            if (cause != null && !cancelledByClient.get() && replied.compareAndSet(false, true)) {
                sendReplyError(replyBinder, callId, cause)
            }
        }
        job.start()
    }

    protected fun <T> dispatchSync(
        reply: Parcel?,
        writeResult: (Parcel, T) -> Unit,
        block: () -> T,
    ) {
        val out = reply ?: return
        try {
            val result = block()
            out.writeInt(BinderRpc.STATUS_OK)
            writeResult(out, result)
        } catch (error: Throwable) {
            out.setDataPosition(0)
            BinderRpc.writeError(out, error)
            if (error is Error) throw error
        }
    }

    protected fun dispatchOneway(block: () -> Unit) {
        try {
            block()
        } catch (error: Throwable) {
            if (error is Error) throw error
            Log.w(TAG, "Unhandled exception in oneway method of $descriptor", error)
        }
    }

    private fun registerCall(key: CallKey, replyBinder: IBinder, entry: ActiveCall): Boolean {
        synchronized(watchLock) {
            val existing = clientWatches[replyBinder]
            if (existing != null) {
                existing.calls.add(entry)
                activeCalls[key] = entry
                return true
            }
            val watch = ClientWatch(replyBinder, ::onClientDied)
            try {
                replyBinder.linkToDeath(watch.recipient, 0)
            } catch (_: RemoteException) {
                return false
            }
            watch.calls.add(entry)
            clientWatches[replyBinder] = watch
            activeCalls[key] = entry
            return true
        }
    }

    private fun unregisterCall(key: CallKey, replyBinder: IBinder, entry: ActiveCall) {
        activeCalls.remove(key, entry)
        synchronized(watchLock) {
            val watch = clientWatches[replyBinder] ?: return
            watch.calls.remove(entry)
            if (watch.calls.isEmpty()) {
                clientWatches.remove(replyBinder)
                unlinkQuietly(replyBinder, watch.recipient)
            }
        }
    }

    private fun onClientDied(replyBinder: IBinder, watch: ClientWatch) {
        val toCancel = synchronized(watchLock) {
            if (clientWatches[replyBinder] !== watch) return
            clientWatches.remove(replyBinder)
            watch.calls.toList().also { watch.calls.clear() }
        }
        for (entry in toCancel) {
            activeCalls.remove(entry.key, entry)
            entry.cancelledByClient.set(true)
            entry.job.cancel()
        }
    }

    private fun <T> sendReplyOk(
        replyBinder: IBinder,
        callId: Long,
        value: T,
        cancelledByClient: AtomicBoolean,
        writeResult: (Parcel, T) -> Unit,
    ) {
        val parcel = Parcel.obtain()
        try {
            parcel.writeInterfaceToken(BinderReplyRouter.DESCRIPTOR)
            parcel.writeLong(callId)
            parcel.writeInt(BinderRpc.STATUS_OK)
            writeResult(parcel, value)
            if (!cancelledByClient.get()) {
                replyBinder.transact(BinderReplyRouter.TX_REPLY, parcel, null, FLAG_ONEWAY)
            }
        } catch (_: RemoteException) {
            // Client died while waiting for the reply.
        } catch (error: Throwable) {
            if (!cancelledByClient.get()) {
                sendReplyError(replyBinder, callId, error)
            }
            if (error is Error) throw error
        } finally {
            parcel.recycle()
        }
    }

    private fun sendReplyError(replyBinder: IBinder, callId: Long, error: Throwable) {
        val parcel = Parcel.obtain()
        try {
            parcel.writeInterfaceToken(BinderReplyRouter.DESCRIPTOR)
            parcel.writeLong(callId)
            BinderRpc.writeError(parcel, error)
            replyBinder.transact(BinderReplyRouter.TX_REPLY, parcel, null, FLAG_ONEWAY)
        } catch (_: RemoteException) {
            // Client died before receiving the error reply.
        } finally {
            parcel.recycle()
        }
    }

    private fun unlinkQuietly(target: IBinder, recipient: IBinder.DeathRecipient) {
        try {
            target.unlinkToDeath(recipient, 0)
        } catch (_: NoSuchElementException) {
            // Already unlinked.
        }
    }

    private companion object {
        const val TAG = "BinderRpcStub"
    }
}

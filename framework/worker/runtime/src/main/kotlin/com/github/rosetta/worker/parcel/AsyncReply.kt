package com.github.rosetta.worker.parcel

import android.os.Binder
import android.os.DeadObjectException
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import android.os.Parcelable
import android.os.RemoteException
import androidx.core.os.ParcelCompat
import java.io.Closeable
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine

/**
 * One-shot Kotlin coroutine continuation channel across an AIDL boundary.
 *
 * Clients pass an [AsyncReply] to a `oneway` AIDL method via [await], [awaitOrNull], or the
 * `IInterface`-adapting overload, suspending without holding any thread while watching target
 * Binder death and propagating coroutine cancellation. Servers hand off execution via [serve]
 * without blocking the Binder thread pool, validating caller identity synchronously before
 * dispatching onto their [CoroutineScope].
 */
@Suppress("TooGenericExceptionCaught") // RPC boundary must deliver every failure to the caller.
class AsyncReply<T> private constructor(
    private val remote: IBinder?,
    private val local: LocalChannel<T>?,
) : Parcelable {
    override fun describeContents(): Int = 0

    override fun writeToParcel(dest: Parcel, flags: Int) {
        dest.writeStrongBinder(requireNotNull(remote))
    }

    /**
     * Validates the caller synchronously on the Binder thread and dispatches [block] onto [scope].
     * Guarantees that either [block] enters once or [onRejected] runs once so incoming FDs/Surfaces
     * never leak on validation failure, client death, or scope cancellation.
     */
    fun serve(
        scope: CoroutineScope,
        validateCaller: () -> Unit = {},
        onRejected: () -> Unit = {},
        block: suspend () -> T,
    ) {
        try {
            validateCaller()
        } catch (error: Throwable) {
            runCatching { onRejected() }.onFailure {}
            deliverError(error)
            if (error is Error) throw error
            return
        }
        val jobRef = AtomicReference<Job?>(null)
        val cancelled = AtomicBoolean(false)
        val cancel = {
            cancelled.set(true)
            jobRef.getAndSet(null)?.cancel(CancellationException("Cancelled by client"))
            Unit
        }
        val death = IBinder.DeathRecipient { cancel() }
        val remoteChannel = if (local == null) requireNotNull(remote) else null
        if (remoteChannel != null) {
            try {
                remoteChannel.linkToDeath(death, 0)
            } catch (_: RemoteException) {
                runCatching { onRejected() }.onFailure {}
                return
            }
        }
        if (!scope.isActive) {
            unlinkQuietly(remoteChannel, death)
            runCatching { onRejected() }.onFailure {}
            deliverError(IllegalStateException("Remote scope is closed"))
            return
        }
        val completed = AtomicBoolean(false)
        val entered = AtomicBoolean(false)
        val job = scope.launch {
            if (!isActive || cancelled.get()) return@launch
            entered.set(true)
            runServerBlock(completed, cancelled, block)
        }
        job.invokeOnCompletion { cause ->
            jobRef.set(null)
            unlinkQuietly(remoteChannel, death)
            if (!entered.get()) {
                runCatching { onRejected() }.onFailure {}
                if (completed.compareAndSet(false, true)) {
                    deliverError(cause ?: IllegalStateException("Remote operation cancelled"))
                }
            }
        }
        jobRef.set(job)
        if (completed.get() || !job.isActive) {
            jobRef.set(null)
        } else if (cancelled.get()) {
            jobRef.getAndSet(null)?.cancel(CancellationException("Cancelled by client"))
        } else {
            publishCancel(cancel)
        }
    }

    /** Synchronously delivers [block]'s outcome; intended for in-process or fake Stubs. */
    fun completeWith(
        validateCaller: () -> Unit = {},
        onRejected: () -> Unit = {},
        block: () -> T,
    ) {
        try {
            validateCaller()
        } catch (error: Throwable) {
            runCatching { onRejected() }.onFailure {}
            deliverError(error)
            if (error is Error) throw error
            return
        }
        try {
            deliverValue(block())
        } catch (error: Throwable) {
            deliverError(error)
            if (error is Error) throw error
        }
    }

    private suspend fun runServerBlock(
        completed: AtomicBoolean,
        cancelled: AtomicBoolean,
        block: suspend () -> T,
    ) {
        try {
            val value = block()
            if (cancelled.get() || !completed.compareAndSet(false, true)) {
                closeQuietly(value)
            } else {
                deliverValue(value)
            }
        } catch (error: Throwable) {
            if (completed.compareAndSet(false, true)) {
                deliverError(error)
            }
            if (error is Error) throw error
        }
    }

    private fun publishCancel(onCancel: () -> Unit) {
        val localChannel = local
        if (localChannel != null) {
            localChannel.attachCancel(onCancel)
            return
        }
        val channel = requireNotNull(remote)
        val token = object : Binder() {
            override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
                if (code == CODE_CANCEL) {
                    data.enforceInterface(CANCEL_DESCRIPTOR)
                    onCancel()
                    return true
                }
                return super.onTransact(code, data, reply, flags)
            }
        }
        val data = Parcel.obtain()
        try {
            data.writeInterfaceToken(RECEIVER_DESCRIPTOR)
            data.writeStrongBinder(token)
            channel.transact(CODE_CANCEL_TOKEN, data, null, IBinder.FLAG_ONEWAY)
        } catch (_: RemoteException) {
            onCancel()
        } finally {
            data.recycle()
        }
    }

    private fun deliverValue(value: T) {
        val localChannel = local
        if (localChannel != null) {
            localChannel.deliverValue(value)
            return
        }
        val channel = requireNotNull(remote)
        val data = Parcel.obtain()
        var written = false
        try {
            data.writeInterfaceToken(RECEIVER_DESCRIPTOR)
            writePayload(data, value)
            written = true
            channel.transact(CODE_RESULT, data, null, IBinder.FLAG_ONEWAY)
        } catch (_: DeadObjectException) {
            // Client already died; FDs written with PARCELABLE_WRITE_RETURN_VALUE are closed.
        } catch (error: Throwable) {
            // Deliver serialization or TransactionTooLargeException failures so caller won't hang.
            deliverError(error)
            if (error is Error) throw error
        } finally {
            data.recycle()
            if (!written) closeQuietly(value)
        }
    }

    private fun deliverError(error: Throwable) {
        val kind = classifyError(error)
        val message = error.message ?: error.javaClass.simpleName
        val localChannel = local
        if (localChannel != null) {
            localChannel.deliverWireError(kind, message)
            return
        }
        val channel = requireNotNull(remote)
        val data = Parcel.obtain()
        try {
            data.writeInterfaceToken(RECEIVER_DESCRIPTOR)
            data.writeInt(kind)
            data.writeString(message)
            channel.transact(CODE_ERROR, data, null, IBinder.FLAG_ONEWAY)
        } catch (_: RemoteException) {
            // Client already died.
        } finally {
            data.recycle()
        }
    }

    private class LocalChannel<T>(
        private val targetBinder: IBinder,
        private val continuation: CancellableContinuation<T>,
        private val allowNull: Boolean,
        private val adaptBinder: ((IBinder) -> T)?,
    ) : Binder() {
        private val finished = AtomicBoolean(false)
        private val cancelled = AtomicBoolean(false)
        private val deathLinked = AtomicBoolean(false)
        private val cancelAction = AtomicReference<(() -> Unit)?>(null)
        private val targetDeath = IBinder.DeathRecipient {
            failLocal(DeadObjectException("Remote binder died during async call"))
        }

        fun linkTarget() {
            targetBinder.linkToDeath(targetDeath, 0)
            deathLinked.set(true)
            if (finished.get()) unlinkTarget()
        }

        fun cancelFromClient() {
            cancelled.set(true)
            if (finished.compareAndSet(false, true)) {
                unlinkTarget()
            }
            cancelAction.getAndSet(null)?.invoke()
        }

        fun attachCancel(action: () -> Unit) {
            if (cancelled.get()) {
                action()
                return
            }
            if (!finished.get()) {
                cancelAction.set(action)
                if (cancelled.get()) {
                    cancelAction.getAndSet(null)?.invoke()
                }
            }
        }

        fun deliverValue(raw: Any?) {
            if (!finished.compareAndSet(false, true)) {
                closeQuietly(raw)
                return
            }
            cleanup()
            if (raw == null && !allowNull) {
                continuation.resumeWithException(
                    IllegalStateException("Remote returned null for non-null AsyncReply"),
                )
                return
            }
            @Suppress("UNCHECKED_CAST") // Type T is guaranteed by the AIDL method signature.
            val typed = raw as T
            continuation.resume(typed) { _, value, _ -> closeQuietly(value) }
        }

        fun deliverWireError(errorKind: Int, message: String?) {
            failLocal(reconstructException(errorKind, message))
        }

        fun failLocal(error: Throwable) {
            if (!finished.compareAndSet(false, true)) return
            cleanup()
            continuation.resumeWithException(error)
        }

        private fun cleanup() {
            unlinkTarget()
            cancelAction.set(null)
        }

        private fun unlinkTarget() {
            if (deathLinked.compareAndSet(true, false)) {
                runCatching { targetBinder.unlinkToDeath(targetDeath, 0) }.onFailure {}
            }
        }

        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean =
            when (code) {
                CODE_CANCEL_TOKEN -> {
                    data.enforceInterface(RECEIVER_DESCRIPTOR)
                    val token = data.readStrongBinder()
                    if (token != null) attachCancel { sendCancel(token) }
                    true
                }

                CODE_RESULT -> {
                    data.enforceInterface(RECEIVER_DESCRIPTOR)
                    val value = try {
                        readPayload(data, adaptBinder)
                    } catch (error: Throwable) {
                        failLocal(error)
                        return true
                    }
                    deliverValue(value)
                    true
                }

                CODE_ERROR -> {
                    data.enforceInterface(RECEIVER_DESCRIPTOR)
                    val kind = data.readInt()
                    val message = data.readString()
                    deliverWireError(kind, message)
                    true
                }

                else -> super.onTransact(code, data, reply, flags)
            }
    }

    companion object {
        private const val RECEIVER_DESCRIPTOR = "com.github.rosetta.worker.parcel.AsyncReply"
        private const val CANCEL_DESCRIPTOR = "com.github.rosetta.worker.parcel.AsyncReply.Cancel"

        private const val CODE_CANCEL_TOKEN = IBinder.FIRST_CALL_TRANSACTION + 0
        private const val CODE_RESULT = IBinder.FIRST_CALL_TRANSACTION + 1
        private const val CODE_ERROR = IBinder.FIRST_CALL_TRANSACTION + 2
        private const val CODE_CANCEL = IBinder.FIRST_CALL_TRANSACTION + 0

        private const val TAG_NULL = 0
        private const val TAG_UNIT = 1
        private const val TAG_PARCELABLE = 2
        private const val TAG_LIST = 3
        private const val TAG_BINDER = 4
        private const val TAG_STRING = 5
        private const val TAG_INT = 6
        private const val TAG_LONG = 7
        private const val TAG_BOOLEAN = 8
        private const val TAG_BYTES = 9

        private const val ERROR_ILLEGAL_STATE = 0
        private const val ERROR_ILLEGAL_ARGUMENT = 1
        private const val ERROR_SECURITY = 2
        private const val ERROR_UNSUPPORTED = 3
        private const val ERROR_NULL_POINTER = 4
        private const val ERROR_DEAD_OBJECT = 5
        private const val ERROR_REMOTE = 6

        // AsyncReply<Nothing> compiles to raw AsyncReply in JVM bytecode for AIDL readTypedObject.
        @JvmField
        val CREATOR: Parcelable.Creator<AsyncReply<Nothing>> =
            object : Parcelable.Creator<AsyncReply<Nothing>> {
                override fun createFromParcel(source: Parcel): AsyncReply<Nothing> =
                    AsyncReply(requireNotNull(source.readStrongBinder()), local = null)

                override fun newArray(size: Int): Array<AsyncReply<Nothing>?> = arrayOfNulls(size)
            }

        /** Invokes a `oneway` AIDL method expecting a non-null result of type [T]. */
        suspend fun <T : Any, S : IInterface> await(
            target: S,
            call: S.(AsyncReply<T>) -> Unit,
        ): T = checkNotNull(awaitInternal(target, allowNull = false, adaptBinder = null, call))

        /** Invokes a `oneway` AIDL method with no return value ([Unit]). */
        suspend fun <S : IInterface> awaitUnit(target: S, call: S.(AsyncReply<Unit>) -> Unit) {
            awaitInternal(target, allowNull = false, adaptBinder = null, call)
        }

        /** Invokes a `oneway` AIDL method returning an [IInterface], adapted via [asInterface]. */
        suspend fun <T : IInterface, S : IInterface> await(
            target: S,
            asInterface: (IBinder) -> T,
            call: S.(AsyncReply<T>) -> Unit,
        ): T = checkNotNull(
            awaitInternal(target, allowNull = false, adaptBinder = asInterface, call),
        )

        /** Invokes a `oneway` AIDL method whose result may be `null`. */
        suspend fun <T : Any, S : IInterface> awaitOrNull(
            target: S,
            call: S.(AsyncReply<T?>) -> Unit,
        ): T? = awaitInternal(target, allowNull = true, adaptBinder = null, call)

        private suspend fun <T, S : IInterface> awaitInternal(
            target: S,
            allowNull: Boolean,
            adaptBinder: ((IBinder) -> T)?,
            call: S.(AsyncReply<T>) -> Unit,
        ): T = suspendCancellableCoroutine { continuation ->
            val channel = LocalChannel(target.asBinder(), continuation, allowNull, adaptBinder)
            continuation.invokeOnCancellation { channel.cancelFromClient() }
            if (!continuation.isActive) return@suspendCancellableCoroutine
            try {
                channel.linkTarget()
                target.call(AsyncReply(remote = channel, local = channel))
            } catch (error: Throwable) {
                channel.failLocal(error)
                if (error is Error) throw error
            }
        }

        private fun sendCancel(token: IBinder) {
            val data = Parcel.obtain()
            try {
                data.writeInterfaceToken(CANCEL_DESCRIPTOR)
                token.transact(CODE_CANCEL, data, null, IBinder.FLAG_ONEWAY)
            } catch (_: RemoteException) {
                // Target process already died or finished.
            } finally {
                data.recycle()
            }
        }

        private fun unlinkQuietly(remote: IBinder?, death: IBinder.DeathRecipient) {
            if (remote != null) {
                runCatching { remote.unlinkToDeath(death, 0) }.onFailure {}
            }
        }

        private fun writePayload(dest: Parcel, value: Any?) {
            when (value) {
                null -> dest.writeInt(TAG_NULL)

                Unit -> dest.writeInt(TAG_UNIT)

                is Parcelable -> {
                    dest.writeInt(TAG_PARCELABLE)
                    dest.writeParcelable(value, Parcelable.PARCELABLE_WRITE_RETURN_VALUE)
                }

                is List<*> -> {
                    dest.writeInt(TAG_LIST)
                    dest.writeInt(value.size)
                    for (item in value) writePayload(dest, item)
                }

                is IInterface -> {
                    dest.writeInt(TAG_BINDER)
                    dest.writeStrongBinder(value.asBinder())
                }

                is IBinder -> {
                    dest.writeInt(TAG_BINDER)
                    dest.writeStrongBinder(value)
                }

                is String -> {
                    dest.writeInt(TAG_STRING)
                    dest.writeString(value)
                }

                is Int -> {
                    dest.writeInt(TAG_INT)
                    dest.writeInt(value)
                }

                is Long -> {
                    dest.writeInt(TAG_LONG)
                    dest.writeLong(value)
                }

                is Boolean -> {
                    dest.writeInt(TAG_BOOLEAN)
                    dest.writeInt(if (value) 1 else 0)
                }

                is ByteArray -> {
                    dest.writeInt(TAG_BYTES)
                    dest.writeByteArray(value)
                }

                else -> throw IllegalArgumentException(
                    "Unsupported AsyncReply payload type: ${value.javaClass.name}",
                )
            }
        }

        private fun <T> readPayload(source: Parcel, adaptBinder: ((IBinder) -> T)?): Any? =
            when (val tag = source.readInt()) {
                TAG_NULL -> null

                TAG_UNIT -> Unit

                TAG_PARCELABLE -> ParcelCompat.readParcelable(
                    source,
                    AsyncReply::class.java.classLoader,
                    Parcelable::class.java,
                )

                TAG_LIST -> {
                    val size = source.readInt()
                    List(size) { readPayload<Any?>(source, null) }
                }

                TAG_BINDER -> {
                    val binder = checkNotNull(source.readStrongBinder()) {
                        "AsyncReply received null IBinder"
                    }
                    adaptBinder?.invoke(binder) ?: binder
                }

                TAG_STRING -> source.readString()

                TAG_INT -> source.readInt()

                TAG_LONG -> source.readLong()

                TAG_BOOLEAN -> source.readInt() != 0

                TAG_BYTES -> source.createByteArray()

                else -> throw IllegalStateException("Unknown AsyncReply payload tag: $tag")
            }

        private fun classifyError(error: Throwable): Int = when (error) {
            is IllegalArgumentException -> ERROR_ILLEGAL_ARGUMENT

            is IllegalStateException -> ERROR_ILLEGAL_STATE

            is SecurityException -> ERROR_SECURITY

            is UnsupportedOperationException -> ERROR_UNSUPPORTED

            is NullPointerException -> ERROR_NULL_POINTER

            is DeadObjectException -> ERROR_DEAD_OBJECT

            is RemoteException -> ERROR_REMOTE

            // Map server CancellationException to IllegalStateException so caller scopes stay intact.
            else -> ERROR_ILLEGAL_STATE
        }

        private fun reconstructException(kind: Int, message: String?): Exception = when (kind) {
            ERROR_ILLEGAL_ARGUMENT -> IllegalArgumentException(message)
            ERROR_ILLEGAL_STATE -> IllegalStateException(message)
            ERROR_SECURITY -> SecurityException(message)
            ERROR_UNSUPPORTED -> UnsupportedOperationException(message)
            ERROR_NULL_POINTER -> NullPointerException(message)
            ERROR_DEAD_OBJECT -> DeadObjectException(message)
            ERROR_REMOTE -> RemoteException(message)
            else -> IllegalStateException(message)
        }

        private fun closeQuietly(value: Any?) {
            when (value) {
                is Closeable -> runCatching { value.close() }.onFailure {}
                is AutoCloseable -> runCatching { value.close() }.onFailure {}
                is List<*> -> value.forEach(::closeQuietly)
            }
        }
    }
}

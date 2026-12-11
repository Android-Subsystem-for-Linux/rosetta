package com.github.rosetta.worker.parcel

import android.os.DeadObjectException
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import android.os.Parcelable
import android.os.RemoteException
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.Continuation
import kotlin.coroutines.CoroutineContext
import kotlin.coroutines.EmptyCoroutineContext
import kotlinx.coroutines.CancellableContinuation

/**
 * Parcelable bridge for a Kotlin [CancellableContinuation] across `oneway` AIDL methods.
 *
 * Clients construct it inside `suspendCancellableCoroutine` and pass it over AIDL; servers treat
 * the unparceled instance as a standard [Continuation] with [invokeOnCancellation].
 */
class ParcelCancellableContinuation<T : Parcelable?> private constructor(
    private val channel: IParcelContinuation,
) : Continuation<T>,
    Parcelable {
    constructor(
        cont: CancellableContinuation<T>,
        target: IInterface? = null,
    ) : this(Channel(cont, target?.asBinder()))

    private val resumed = AtomicBoolean(false)

    @Volatile
    private var clientDeath: IBinder.DeathRecipient? = null

    override val context: CoroutineContext get() = EmptyCoroutineContext

    override fun resumeWith(result: Result<T>) {
        if (!resumed.compareAndSet(false, true)) return
        unlink(channel.asBinder(), clientDeath)
        clientDeath = null
        try {
            channel.onResume(ParcelResult(result))
        } catch (_: RemoteException) {
            // Client died; nothing left to resume.
        }
    }

    fun invokeOnCancellation(handler: () -> Unit) {
        if (resumed.get()) return
        val binder = channel.asBinder()
        val death = IBinder.DeathRecipient { handler() }
        clientDeath = death
        try {
            binder.linkToDeath(death, 0)
            if (resumed.get()) {
                unlink(binder, death)
                clientDeath = null
                return
            }
            channel.onCancelToken(
                object : IAsyncCancel.Stub() {
                    override fun cancel() {
                        unlink(binder, death)
                        handler()
                    }
                },
            )
        } catch (_: RemoteException) {
            unlink(binder, death)
            clientDeath = null
            handler()
        }
    }

    override fun describeContents(): Int = 0

    override fun writeToParcel(dest: Parcel, flags: Int) {
        dest.writeStrongBinder(channel.asBinder())
    }

    private class Channel<T : Parcelable?>(
        private val cont: CancellableContinuation<T>,
        private val target: IBinder?,
    ) : IParcelContinuation.Stub() {
        private val done = AtomicBoolean(false)
        private val death = IBinder.DeathRecipient { finish(Result.failure(DeadObjectException())) }
        private var cancelToken: IAsyncCancel? = null
        private var cancelled = false

        init {
            cont.invokeOnCancellation {
                val token = synchronized(this) {
                    cancelled = true
                    cancelToken.also { cancelToken = null }
                }
                unlink(target, death)
                cancelQuietly(token)
            }
            if (target != null) {
                try {
                    target.linkToDeath(death, 0)
                } catch (e: RemoteException) {
                    finish(Result.failure(e))
                }
            }
        }

        override fun onCancelToken(token: IAsyncCancel?) {
            val shouldCancel = synchronized(this) {
                if (cancelled) {
                    true
                } else {
                    cancelToken = token
                    false
                }
            }
            if (shouldCancel) cancelQuietly(token)
        }

        override fun onResume(result: ParcelResult?) {
            @Suppress("UNCHECKED_CAST") // AIDL wire type is erased; producer matches T.
            val typed = result?.value as? Result<T>
                ?: Result.failure(IllegalStateException("Missing ParcelResult"))
            finish(typed)
        }

        private fun finish(result: Result<T>) {
            if (!done.compareAndSet(false, true)) return
            unlink(target, death)
            cont.resumeWith(result)
        }
    }

    companion object {
        private fun unlink(binder: IBinder?, death: IBinder.DeathRecipient?) {
            if (binder == null || death == null) return
            try {
                binder.unlinkToDeath(death, 0)
            } catch (_: NoSuchElementException) {
                // Already unlinked.
            }
        }

        private fun cancelQuietly(token: IAsyncCancel?) {
            if (token == null) return
            try {
                token.cancel()
            } catch (_: RemoteException) {
                // Remote already gone.
            }
        }

        // ParcelCancellableContinuation<Nothing> erases to raw type in JVM bytecode for AIDL.
        @JvmField
        val CREATOR: Parcelable.Creator<ParcelCancellableContinuation<Nothing>> =
            object : Parcelable.Creator<ParcelCancellableContinuation<Nothing>> {
                override fun createFromParcel(
                    source: Parcel,
                ): ParcelCancellableContinuation<Nothing> = ParcelCancellableContinuation(
                    requireNotNull(
                        IParcelContinuation.Stub.asInterface(source.readStrongBinder()),
                    ) { "Missing IParcelContinuation binder" },
                )

                override fun newArray(size: Int): Array<ParcelCancellableContinuation<Nothing>?> =
                    arrayOfNulls(size)
            }
    }
}

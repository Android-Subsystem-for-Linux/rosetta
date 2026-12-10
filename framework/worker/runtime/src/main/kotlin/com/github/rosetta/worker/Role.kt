package com.github.rosetta.worker

import android.content.Context
import android.os.Binder
import android.os.IInterface
import android.os.Parcelable
import android.os.RemoteException
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.ParcelUnit
import com.github.rosetta.worker.parcel.WorkerRef
import kotlinx.coroutines.CoroutineScope

abstract class Role<Arguments : Parcelable, Endpoint : IInterface>(
    protected val arguments: Arguments,
    protected val environment: WorkerEnvironment,
) {
    protected val context: Context get() = environment.context
    protected val applicationContext: Context get() = context.applicationContext
    protected val scope: CoroutineScope get() = environment.scope

    /** Whether the Worker retains its own Service binding so it can outlive a Supervisor restart. */
    open val retainSelf: Boolean get() = false

    abstract val endpoint: Endpoint

    open suspend fun bound() {}

    /** Supervisor's object for this Worker, delivered after creation and after each restart. */
    open suspend fun attachHost(host: IWorkerHost) {}

    /** The child Workers this Worker binds itself, for adoption by a restarted Supervisor. */
    open suspend fun children(): List<WorkerRef> = emptyList()

    /** Releases children that can be recreated when Worker components run out. */
    open suspend fun trim() {}

    abstract suspend fun close()

    protected fun <Result : Parcelable?> asyncBinder(
        reply: AsyncReply<Result>,
        onRejected: () -> Unit = {},
        action: suspend () -> Result,
    ) = reply.serve(scope, ::checkCaller, onRejected, action)

    protected fun asyncUnit(
        reply: AsyncReply<ParcelUnit>,
        onRejected: () -> Unit = {},
        action: suspend () -> Unit,
    ) = AsyncReply.serveUnit(reply, scope, ::checkCaller, onRejected, action)

    @Suppress("TooGenericExceptionCaught") // Wraps non-RuntimeExceptions for synchronous Binder.
    protected fun <Result> syncBinder(action: () -> Result): Result {
        checkCaller()
        return try {
            action()
        } catch (error: Throwable) {
            // Binder carries RuntimeException/RemoteException, not checked Exceptions from FFI.
            when (error) {
                is RuntimeException, is RemoteException, is Error -> throw error
                else -> throw IllegalStateException(error.message, error)
            }
        }
    }

    private fun checkCaller() {
        check(Binder.getCallingUid() == context.applicationInfo.uid)
    }
}

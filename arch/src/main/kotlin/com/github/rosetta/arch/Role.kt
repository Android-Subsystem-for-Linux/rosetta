package com.github.rosetta.arch

import android.content.Context
import android.os.Binder
import android.os.IInterface
import android.os.Parcelable
import android.os.RemoteException
import com.github.rosetta.arch.parcel.WorkerRef
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.runBlocking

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

    /** Extensions this Role chooses to run inside its Worker process. */
    open fun extensions(): List<ExtensionRequest> = emptyList()

    open suspend fun bound() {}

    /** Supervisor's object for this Worker, delivered after creation and after each restart. */
    open suspend fun attachHost(host: IWorkerHost) {}

    /** The child Workers this Worker binds itself, for adoption by a restarted Supervisor. */
    open suspend fun children(): List<WorkerRef> = emptyList()

    /** Releases children that can be recreated when Worker components run out. */
    open suspend fun trim() {}

    abstract suspend fun close()

    protected fun <Result> fromBinder(action: suspend () -> Result): Result {
        val uid = Binder.getCallingUid()
        check(uid == context.applicationInfo.uid)
        return runCatching {
            runBlocking(scope.coroutineContext) { action() }
        }.getOrElse { error ->
            // Binder carries RuntimeException/RemoteException, not gomobile's checked Exception.
            when (error) {
                is RuntimeException, is RemoteException, is Error -> throw error
                else -> throw IllegalStateException(error.message, error)
            }
        }
    }
}

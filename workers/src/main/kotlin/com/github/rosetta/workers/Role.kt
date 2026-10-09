package com.github.rosetta.workers

import android.content.Context
import android.os.Binder
import android.os.IInterface
import android.os.Parcelable
import android.os.RemoteException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.runBlocking

abstract class Role<Arguments : Parcelable, Endpoint : IInterface>(
    protected val arguments: Arguments,
    protected val environment: WorkerEnvironment,
) {
    protected val context: Context get() = environment.context
    protected val applicationContext: Context get() = context.applicationContext
    protected val scope: CoroutineScope get() = environment.scope

    abstract val endpoint: Endpoint
    open suspend fun bound() {}
    abstract suspend fun close()

    protected fun <Result> fromBinder(action: suspend () -> Result): Result {
        val uid = Binder.getCallingUid()
        check(uid == context.applicationInfo.uid)
        return runCatching {
            runBlocking(scope.coroutineContext.minusKey(Job)) { action() }
        }.getOrElse { error ->
            // Binder carries RuntimeException/RemoteException, not gomobile's checked Exception.
            when (error) {
                is RuntimeException, is RemoteException, is Error -> throw error
                else -> throw IllegalStateException(error.message, error)
            }
        }
    }
}

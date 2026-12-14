package com.github.rosetta.worker

import android.content.Context
import android.os.Parcelable
import com.github.rosetta.worker.parcel.WorkerRef
import kotlinx.coroutines.CoroutineScope

abstract class Role<Arguments : Parcelable, Endpoint : Any>(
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
    open suspend fun attachHost(host: WorkerHost) {}

    /** The child Workers this Worker binds itself, for adoption by a restarted Supervisor. */
    open suspend fun children(): List<WorkerRef> = emptyList()

    /** Releases children that can be recreated when Worker components run out. */
    open suspend fun trim() {}

    abstract suspend fun close()
}

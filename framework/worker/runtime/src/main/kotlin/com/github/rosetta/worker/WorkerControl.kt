package com.github.rosetta.worker

import com.github.rosetta.binder.annotations.BinderService
import com.github.rosetta.binder.annotations.Oneway
import com.github.rosetta.worker.parcel.WorkerConnection
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRef

/** Process-level control channel exposed by [WorkerService] to Supervisor. */
@BinderService
interface WorkerControl {
    suspend fun connect(): WorkerConnection

    suspend fun attachHost(host: WorkerHost)

    suspend fun children(): List<WorkerRef>

    suspend fun trim()

    /** Matches [expectedId] against the Worker's birth ID before terminating the process. */
    @Oneway
    fun stop(expectedId: WorkerId)
}

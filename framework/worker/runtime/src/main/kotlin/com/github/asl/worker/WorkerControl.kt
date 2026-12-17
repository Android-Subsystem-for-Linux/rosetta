package com.github.asl.worker

import com.github.asl.binder.annotations.BinderService
import com.github.asl.binder.annotations.Oneway
import com.github.asl.worker.parcel.WorkerConnection
import com.github.asl.worker.parcel.WorkerId
import com.github.asl.worker.parcel.WorkerRef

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

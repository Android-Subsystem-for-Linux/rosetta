package com.github.asl.worker

import com.github.asl.binder.annotations.BinderService
import com.github.asl.worker.parcel.NamedWorker
import com.github.asl.worker.parcel.SpawnedWorker
import com.github.asl.worker.parcel.WorkerId
import com.github.asl.worker.parcel.WorkerInfo
import com.github.asl.worker.parcel.WorkerRequest

/** Top-level Worker process tree entry point served by [SupervisorService]. */
@BinderService
interface Supervisor {
    suspend fun spawn(request: WorkerRequest): SpawnedWorker

    /** Returns the named Worker if present; [NamedWorker.endpoint] is null when it is DEAD. */
    suspend fun find(name: String): NamedWorker?

    suspend fun listWorkers(): List<WorkerInfo>

    suspend fun stopWorker(id: WorkerId)
}

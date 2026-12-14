package com.github.rosetta.worker

import com.github.rosetta.binder.annotations.BinderService
import com.github.rosetta.worker.parcel.NamedWorker
import com.github.rosetta.worker.parcel.SpawnedWorker
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerInfo
import com.github.rosetta.worker.parcel.WorkerRequest

/** Top-level Worker process tree entry point served by [SupervisorService]. */
@BinderService
interface Supervisor {
    suspend fun spawn(request: WorkerRequest): SpawnedWorker

    /** Returns the named Worker if present; [NamedWorker.endpoint] is null when it is DEAD. */
    suspend fun find(name: String): NamedWorker?

    suspend fun listWorkers(): List<WorkerInfo>

    suspend fun stopWorker(id: WorkerId)
}

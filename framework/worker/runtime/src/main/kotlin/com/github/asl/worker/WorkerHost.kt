package com.github.asl.worker

import com.github.asl.binder.annotations.BinderService
import com.github.asl.worker.parcel.AssetFileResult
import com.github.asl.worker.parcel.SpawnedWorker
import com.github.asl.worker.parcel.WorkerId
import com.github.asl.worker.parcel.WorkerRequest

/** Per-Worker handle from Supervisor allowing a Worker to manage its own children and assets. */
@BinderService
interface WorkerHost {
    suspend fun spawn(request: WorkerRequest): SpawnedWorker

    suspend fun stop(child: WorkerId)

    suspend fun exited(code: Int)

    suspend fun openAssetFd(name: String): AssetFileResult
}

package com.github.rosetta.workers.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.proto.hosted.ExecutorReady
import com.github.rosetta.workers.IExecutor
import kotlinx.parcelize.Parcelize

@Parcelize
data class ExecutorBinding(
    val worker: WorkerRef,
    private val endpoint: IBinder,
    val ready: ParcelProtobuf<ExecutorReady>,
) : Parcelable {
    constructor(worker: WorkerRef, service: IExecutor, ready: ParcelProtobuf<ExecutorReady>) :
        this(worker, service.asBinder(), ready)

    val id get() = worker.id
    val service: IExecutor get() = IExecutor.Stub.asInterface(endpoint)
}

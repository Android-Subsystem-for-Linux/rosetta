package com.github.rosetta.core.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.core.IExecutor
import com.github.rosetta.proto.hosted.ExecutorReady
import kotlinx.parcelize.Parcelize

@Parcelize
data class ExecutorBinding(
    val worker: WorkerRef,
    private val endpoint: IBinder,
    val ready: ParcelProtobufMessage<ExecutorReady>,
) : Parcelable {
    constructor(
        worker: WorkerRef,
        service: IExecutor,
        ready: ParcelProtobufMessage<ExecutorReady>,
    ) : this(worker, service.asBinder(), ready)

    val id get() = worker.id
    val service: IExecutor get() = IExecutor.Stub.asInterface(endpoint)
}

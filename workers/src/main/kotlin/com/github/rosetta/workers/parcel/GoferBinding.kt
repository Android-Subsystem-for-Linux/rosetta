package com.github.rosetta.workers.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.workers.IGofer
import kotlinx.parcelize.Parcelize

@Parcelize
data class GoferBinding(val worker: WorkerRef, private val endpoint: IBinder) : Parcelable {
    constructor(worker: WorkerRef, service: IGofer) : this(worker, service.asBinder())

    val id get() = worker.id
    val service: IGofer get() = IGofer.Stub.asInterface(endpoint)
}

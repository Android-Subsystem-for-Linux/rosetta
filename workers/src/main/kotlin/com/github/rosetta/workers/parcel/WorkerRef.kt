package com.github.rosetta.workers.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.workers.IWorker
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerRef(
    val launch: WorkerLaunch,
    val component: String,
    val instanceToken: String,
    private val management: IBinder,
) : Parcelable {
    constructor(
        launch: WorkerLaunch,
        component: String,
        instanceToken: String,
        service: IWorker,
    ) : this(launch, component, instanceToken, service.asBinder())

    val id get() = launch.id
    val binder get() = management
    val service: IWorker get() = IWorker.Stub.asInterface(management)
}

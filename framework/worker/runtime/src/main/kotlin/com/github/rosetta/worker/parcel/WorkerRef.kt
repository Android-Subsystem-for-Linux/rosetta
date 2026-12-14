package com.github.rosetta.worker.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.binder.BinderRpc
import com.github.rosetta.worker.WorkerControl
import com.github.rosetta.worker.WorkerControlBinder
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
        service: WorkerControl,
    ) : this(launch, component, instanceToken, BinderRpc.binderOf(service))

    val id get() = launch.id
    val binder get() = management
    val service: WorkerControl get() = WorkerControlBinder.asClient(management)
}

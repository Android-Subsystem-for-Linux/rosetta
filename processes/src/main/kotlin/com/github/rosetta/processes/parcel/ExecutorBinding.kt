package com.github.rosetta.processes.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.processes.IExecutor
import kotlinx.parcelize.Parcelize

@Parcelize
data class ExecutorBinding(
    val launch: SandboxLaunch.Executor,
    val component: String,
    private val endpoint: IBinder,
    val ready: ExecutorReady,
) : Parcelable {
    constructor(
        launch: SandboxLaunch.Executor,
        component: String,
        service: IExecutor,
        ready: ExecutorReady,
    ) :
        this(launch, component, service.asBinder(), ready)
    val id get() = launch.id
    val binder get() = endpoint
    val service: IExecutor get() = IExecutor.Stub.asInterface(endpoint)
}

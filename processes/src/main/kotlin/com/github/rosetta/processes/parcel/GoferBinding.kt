package com.github.rosetta.processes.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.processes.IGofer
import kotlinx.parcelize.Parcelize

@Parcelize
data class GoferBinding(
    val launch: SystemLaunch.Gofer,
    val component: String,
    private val endpoint: IBinder,
) : Parcelable {
    constructor(launch: SystemLaunch.Gofer, component: String, service: IGofer) :
        this(launch, component, service.asBinder())
    val id get() = launch.id
    val binder get() = endpoint
    val service: IGofer get() = IGofer.Stub.asInterface(endpoint)
}

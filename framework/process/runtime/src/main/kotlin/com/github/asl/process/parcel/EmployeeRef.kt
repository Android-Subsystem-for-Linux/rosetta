package com.github.asl.process.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.asl.binder.BinderRpc
import com.github.asl.process.EmployeeControl
import com.github.asl.process.EmployeeControlBinder
import kotlinx.parcelize.Parcelize

@Parcelize
data class EmployeeRef(
    val launch: EmployeeLaunch,
    val component: String,
    val instanceToken: String,
    private val management: IBinder,
) : Parcelable {
    constructor(
        launch: EmployeeLaunch,
        component: String,
        instanceToken: String,
        service: EmployeeControl,
    ) : this(launch, component, instanceToken, BinderRpc.binderOf(service))

    val id get() = launch.id
    val binder get() = management
    val service: EmployeeControl get() = EmployeeControlBinder.asClient(management)
}

package com.github.rosetta.workers.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.workers.IGofer
import kotlinx.parcelize.Parcelize

@Parcelize
data class GoferInfo(val goferBinder: IBinder, val lease: WorkerLease) : Parcelable {
    fun gofer(): IGofer = IGofer.Stub.asInterface(goferBinder)
}

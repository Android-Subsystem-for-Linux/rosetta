package com.github.rosetta.sys.core.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.sys.core.IExecSession
import kotlinx.parcelize.Parcelize

@Parcelize
data class ExecSessionRef(val binder: IBinder) : Parcelable {
    fun asSession(): IExecSession = IExecSession.Stub.asInterface(binder)
}

package com.github.rosetta.workers.parcel

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** 仅供 JVM 宿主接续 AMS 绑定。组件信息不会传入 Go/Rust。 */
@Parcelize
data class WorkerLease(val shell: IBinder, val component: String, val params: SpawnParams, val pid: Int, val uid: Int, val instanceId: String) : Parcelable

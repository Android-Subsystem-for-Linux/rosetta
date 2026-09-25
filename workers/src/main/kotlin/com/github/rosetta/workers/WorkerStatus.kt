/*
 * WorkerStatus.kt —— IWorker.status() 的 parcelable 实现件(最小
 * 观测面;role/container_id 已随收割面文件化退役——认领/收割的
 * 真相在 slots/<N>.json,不经 AIDL)。手写 Parcelable(零插件依赖);
 * 字段序与 writeToParcel/createFromParcel 严格对偶。
 */
package com.github.rosetta.workers

import android.os.Parcel
import android.os.Parcelable

class WorkerStatus(
    @JvmField val procName: String,
    @JvmField val pid: Int,
    /** onBind 累计次数(bind 风暴/重发行为取证)。 */
    @JvmField val onBindCount: Int,
) : Parcelable {

    override fun describeContents(): Int = 0

    override fun writeToParcel(p: Parcel, flags: Int) {
        p.writeString(procName)
        p.writeInt(pid)
        p.writeInt(onBindCount)
    }

    companion object {
        @JvmField
        val CREATOR = object : Parcelable.Creator<WorkerStatus> {
            override fun createFromParcel(p: Parcel): WorkerStatus = WorkerStatus(
                p.readString() ?: "",
                p.readInt(),
                p.readInt(),
            )

            override fun newArray(size: Int): Array<WorkerStatus?> = arrayOfNulls(size)
        }
    }
}

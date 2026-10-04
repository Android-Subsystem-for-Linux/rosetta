/* AddressSpaceInfo:spawnAddressSpace 的回包(对象代理+容量)。
 * parcelable 含 binder 引用合法(writeStrongBinder)。 */
package com.github.rosetta.workers.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.workers.ISandbox
import kotlinx.parcelize.Parcelize

@Parcelize
data class AddressSpaceInfo(
    val spaceBinder: IBinder,
    val capacity: Long,
    val pid:Int,
    val syscallTid:Int,
    val lease:WorkerLease,
) : Parcelable {
    fun space(): ISandbox = ISandbox.Stub.asInterface(spaceBinder)

    companion object {
        fun of(space: ISandbox, result:AttachResult, lease:WorkerLease): AddressSpaceInfo =
            AddressSpaceInfo(space.asBinder(),result.capacity,result.pid,result.syscallTid,lease)
    }
}

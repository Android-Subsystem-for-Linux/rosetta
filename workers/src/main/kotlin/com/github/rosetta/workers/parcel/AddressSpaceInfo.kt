/* AddressSpaceInfo:spawnAddressSpace 的回包(对象代理+容量)。
 * parcelable 含 binder 引用合法(writeStrongBinder)。 */
package com.github.rosetta.workers.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.workers.IAddressSpace
import kotlinx.parcelize.Parcelize

@Parcelize
data class AddressSpaceInfo(
    val spaceBinder: IBinder,
    val capacity: Long,
) : Parcelable {
    fun space(): IAddressSpace = IAddressSpace.Stub.asInterface(spaceBinder)

    companion object {
        fun of(space: IAddressSpace, capacity: Long): AddressSpaceInfo =
            AddressSpaceInfo(space.asBinder(), capacity)
    }
}

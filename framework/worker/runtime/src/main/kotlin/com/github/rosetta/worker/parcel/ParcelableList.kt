package com.github.rosetta.worker.parcel

import android.os.Parcel
import android.os.Parcelable
import androidx.core.os.ParcelCompat

class ParcelableList<out T : Parcelable>(val items: List<T>) : Parcelable {
    override fun describeContents(): Int = 0

    override fun writeToParcel(dest: Parcel, flags: Int) {
        dest.writeParcelableList(items, flags)
    }

    companion object {
        // ParcelableList<Nothing> 在 Kotlin 里是任意 ParcelableList<X> 的子类型。
        @JvmField
        val CREATOR: Parcelable.Creator<ParcelableList<Nothing>> =
            object : Parcelable.Creator<ParcelableList<Nothing>> {
                @Suppress("UNCHECKED_CAST") // Element type T is enforced by the AIDL signature.
                override fun createFromParcel(source: Parcel): ParcelableList<Nothing> {
                    val items = ParcelCompat.readParcelableList(
                        source,
                        ArrayList(),
                        ParcelableList::class.java.classLoader,
                        Parcelable::class.java,
                    )
                    return ParcelableList(items) as ParcelableList<Nothing>
                }

                override fun newArray(size: Int): Array<ParcelableList<Nothing>?> =
                    arrayOfNulls(size)
            }
    }
}

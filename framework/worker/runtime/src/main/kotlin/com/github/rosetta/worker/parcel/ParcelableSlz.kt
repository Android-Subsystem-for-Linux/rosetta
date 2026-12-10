package com.github.rosetta.worker.parcel

import android.os.Parcel
import android.os.Parcelable
import androidx.core.os.ParcelCompat
import java.io.Serializable

class ParcelableSlz<out T : Serializable>(val payload: T) : Parcelable {
    override fun describeContents(): Int = 0

    override fun writeToParcel(dest: Parcel, flags: Int) {
        dest.writeSerializable(payload)
    }

    companion object {
        // ParcelableSlz<Nothing> 在 Kotlin 里是任意 ParcelableSlz<X> 的子类型。
        @JvmField
        val CREATOR: Parcelable.Creator<ParcelableSlz<Nothing>> =
            object : Parcelable.Creator<ParcelableSlz<Nothing>> {
                @Suppress("UNCHECKED_CAST") // Type T is enforced by the AIDL method signature.
                override fun createFromParcel(source: Parcel): ParcelableSlz<Nothing> =
                    ParcelableSlz(
                        requireNotNull(
                            ParcelCompat.readSerializable(
                                source,
                                ParcelableSlz::class.java.classLoader,
                                Serializable::class.java,
                            ),
                        ),
                    ) as ParcelableSlz<Nothing>

                override fun newArray(size: Int): Array<ParcelableSlz<Nothing>?> =
                    arrayOfNulls(size)
            }
    }
}

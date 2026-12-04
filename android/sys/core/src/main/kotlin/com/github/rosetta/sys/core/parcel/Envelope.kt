package com.github.rosetta.sys.core.parcel

import android.os.Parcel
import android.os.Parcelable
import java.io.Serializable

class Envelope<out T : Serializable>(val payload: T) : Parcelable {
    override fun describeContents(): Int = 0

    override fun writeToParcel(dest: Parcel, flags: Int) {
        dest.writeSerializable(payload)
    }

    companion object {
        // Envelope<Nothing> 在 Kotlin 里是任意 Envelope<X> 的子类型。
        @JvmField
        val CREATOR: Parcelable.Creator<Envelope<Nothing>> =
            object : Parcelable.Creator<Envelope<Nothing>> {
                @Suppress("DEPRECATION", "UNCHECKED_CAST")
                override fun createFromParcel(source: Parcel): Envelope<Nothing> =
                    Envelope(requireNotNull(source.readSerializable())) as Envelope<Nothing>

                override fun newArray(size: Int): Array<Envelope<Nothing>?> = arrayOfNulls(size)
            }
    }
}

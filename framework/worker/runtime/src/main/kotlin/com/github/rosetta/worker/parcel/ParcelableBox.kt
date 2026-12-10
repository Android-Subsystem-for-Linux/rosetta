package com.github.rosetta.worker.parcel

import android.os.Parcel
import android.os.Parcelable
import androidx.core.os.ParcelCompat

/** Polymorphic [Parcelable] carrier for [IAsyncReplyChannel.onResult]. */
class ParcelableBox(val value: Parcelable?) : Parcelable {
    override fun describeContents(): Int = value?.describeContents() ?: 0

    override fun writeToParcel(dest: Parcel, flags: Int) {
        dest.writeParcelable(value, flags)
    }

    companion object {
        @JvmField
        val CREATOR: Parcelable.Creator<ParcelableBox> =
            object : Parcelable.Creator<ParcelableBox> {
                override fun createFromParcel(source: Parcel): ParcelableBox = ParcelableBox(
                    ParcelCompat.readParcelable(
                        source,
                        ParcelableBox::class.java.classLoader,
                        Parcelable::class.java,
                    ),
                )

                override fun newArray(size: Int): Array<ParcelableBox?> = arrayOfNulls(size)
            }
    }
}

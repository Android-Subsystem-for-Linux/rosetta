package com.github.rosetta.worker.parcel

import android.os.BadParcelableException
import android.os.Parcel
import android.os.Parcelable
import androidx.core.os.ParcelCompat

/** Carries a Kotlin [Result] of a [Parcelable] (or exception) across AIDL via [Parcel.writeException]. */
class ParcelResult(val value: Result<Parcelable?>) : Parcelable {
    override fun describeContents(): Int =
        (value.getOrNull()?.describeContents() ?: 0) and Parcelable.CONTENTS_FILE_DESCRIPTOR

    override fun writeToParcel(dest: Parcel, flags: Int) {
        val error = value.exceptionOrNull()
        if (error == null) {
            dest.writeNoException()
            // PARCELABLE_WRITE_RETURN_VALUE lets FD-bearing Parcelables close their sender-side FD.
            dest.writeParcelable(
                value.getOrNull(),
                flags or Parcelable.PARCELABLE_WRITE_RETURN_VALUE,
            )
        } else {
            dest.writeException(asParcelableException(error))
        }
    }

    companion object {
        private fun asParcelableException(error: Throwable): Exception = when (error) {
            is SecurityException,
            is BadParcelableException,
            is IllegalArgumentException,
            is NullPointerException,
            is IllegalStateException,
            is UnsupportedOperationException,
            -> error

            else -> IllegalStateException(error.message, error)
        }

        @JvmField
        val CREATOR: Parcelable.Creator<ParcelResult> = object : Parcelable.Creator<ParcelResult> {
            override fun createFromParcel(source: Parcel): ParcelResult = ParcelResult(
                runCatching {
                    source.readException()
                    ParcelCompat.readParcelable(
                        source,
                        ParcelResult::class.java.classLoader,
                        Parcelable::class.java,
                    )
                },
            )

            override fun newArray(size: Int): Array<ParcelResult?> = arrayOfNulls(size)
        }
    }
}

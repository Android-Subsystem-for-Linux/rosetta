package com.github.rosetta.worker.parcel

import android.os.ParcelFileDescriptor
import android.os.Parcelable
import java.io.Closeable
import kotlinx.parcelize.Parcelize

/** An owned return FD on success, or the host errno when it could not be opened. */
@Parcelize
data class AssetFileResult(val file: ParcelFileDescriptor?, val errno: Int) :
    Parcelable,
    Closeable {
    override fun close() {
        file?.close()
    }
}

package com.github.rosetta.workers.parcel

import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.rosetta.proto.hosted.MountBatchMetadata
import kotlinx.parcelize.Parcelize

@Parcelize
data class MountDelivery(
    val metadata: MountBatchMetadata,
    val descriptors: Array<ParcelFileDescriptor>,
) : Parcelable {
    override fun describeContents(): Int =
        if (descriptors.isNotEmpty()) Parcelable.CONTENTS_FILE_DESCRIPTOR else 0
}

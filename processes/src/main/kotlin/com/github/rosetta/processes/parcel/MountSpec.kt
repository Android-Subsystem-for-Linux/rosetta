package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/* 一个 gofer 挂载源(对齐现行 Go GoferSource{Path, ReadOnly})。 */
@Parcelize
data class MountSpec(
    val path: String,
    val readOnly: Boolean,
    val hostUDS: String = "none",
    val hostFifo: String = "none",
) : Parcelable

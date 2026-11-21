package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class ContainerState(
    val info: ContainerInfo,
    val sentryPid: Int?,
    val bundlePath: String?,
    val annotations: Map<String, String>,
) : Parcelable

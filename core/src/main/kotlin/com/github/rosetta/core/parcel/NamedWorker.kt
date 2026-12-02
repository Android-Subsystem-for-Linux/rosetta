package com.github.rosetta.core.parcel

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.spi.parcel.WorkerLaunch
import kotlinx.parcelize.Parcelize

/**
 * A named top-level Worker with the launch it was born with; endpoint is null after it died
 * until it is stopped.
 */
@Parcelize
data class NamedWorker(val info: WorkerInfo, val launch: WorkerLaunch, val endpoint: IBinder?) :
    Parcelable

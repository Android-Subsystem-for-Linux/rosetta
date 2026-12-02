package com.github.rosetta.arch.parcel

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/**
 * A named top-level Worker with the launch it was born with; endpoint is null after it died
 * until it is stopped.
 */
@Parcelize
data class NamedWorker(val info: WorkerInfo, val launch: WorkerLaunch, val endpoint: IBinder?) :
    Parcelable

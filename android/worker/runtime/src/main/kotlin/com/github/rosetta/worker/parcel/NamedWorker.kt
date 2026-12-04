package com.github.rosetta.worker.parcel

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/**
 * A named Worker with the launch it was born with; for a named top-level Worker, endpoint is null
 * after it died until it is stopped.
 */
@Parcelize
data class NamedWorker(val info: WorkerInfo, val launch: WorkerLaunch, val endpoint: IBinder?) :
    Parcelable

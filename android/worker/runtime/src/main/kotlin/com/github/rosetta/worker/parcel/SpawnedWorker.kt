package com.github.rosetta.worker.parcel

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** A connected Worker: its identity for binding and adoption, and its role endpoint. */
@Parcelize
data class SpawnedWorker(val worker: WorkerRef, val endpoint: IBinder) : Parcelable {
    val id get() = worker.id
}

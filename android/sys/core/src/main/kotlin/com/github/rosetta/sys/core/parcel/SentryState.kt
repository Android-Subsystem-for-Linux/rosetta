package com.github.rosetta.sys.core.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** A container's state as its Sentry reports it; pid is the Sentry process. */
@Parcelize
data class SentryState(val state: Int, val exitCode: Int, val pid: Int) : Parcelable {
    companion object {
        const val STATE_CREATING = 0
        const val STATE_CREATED = 1
        const val STATE_RUNNING = 2
        const val STATE_PAUSED = 3
        const val STATE_STOPPED = 4
    }
}

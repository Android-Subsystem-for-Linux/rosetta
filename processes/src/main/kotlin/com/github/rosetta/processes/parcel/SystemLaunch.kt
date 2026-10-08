package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

sealed interface SystemLaunch : Parcelable {
    val id: SystemId
    val role: SystemRole

    @Parcelize
    data class Sentry(override val id: SystemId, val containerId: String, val specJson: String) :
        SystemLaunch {
        override val role get() = SystemRole.SENTRY
    }

    @Parcelize
    data class Gofer(override val id: SystemId, val ownerSentryId: SystemId) : SystemLaunch {
        override val role get() = SystemRole.GOFER
    }
}

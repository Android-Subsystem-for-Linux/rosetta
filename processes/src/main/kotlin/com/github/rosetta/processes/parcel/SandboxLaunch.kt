package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

sealed interface SandboxLaunch : Parcelable {
    val id: SandboxId
    val role: SandboxRole

    @Parcelize
    data class Executor(
        override val id: SandboxId,
        val ownerSentryId: SystemId,
        val nativeThreads: Int,
    ) : SandboxLaunch {
        init {
            require(nativeThreads in 1..MAX_NATIVE_THREADS)
        }
        override val role get() = SandboxRole.EXECUTOR

        private companion object {
            const val MAX_NATIVE_THREADS = 128
        }
    }

    @Parcelize
    data class Probe(override val id: SandboxId, val operationId: String) : SandboxLaunch {
        override val role get() = SandboxRole.PROBE
    }
}

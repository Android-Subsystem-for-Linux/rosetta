package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SandboxInfo(
    val id: SandboxId,
    val role: SandboxRole,
    val component: String?,
    val state: ProcessState,
    val ownerSentryId: SystemId?,
    val operationId: String?,
    val usage: ExecutorUsage?,
) : Parcelable

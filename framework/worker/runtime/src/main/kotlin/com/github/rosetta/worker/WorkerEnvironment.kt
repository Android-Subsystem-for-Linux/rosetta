package com.github.rosetta.worker

import android.content.Context
import com.github.rosetta.worker.parcel.WorkerLaunch
import kotlinx.coroutines.CoroutineScope

class WorkerEnvironment internal constructor(
    val context: Context,
    val launch: WorkerLaunch,
    val scope: CoroutineScope,
    val roles: RoleFactoryRegistry,
    val terminate: () -> Unit,
)

package com.github.rosetta.arch

import android.content.Context
import com.github.rosetta.arch.parcel.WorkerLaunch
import kotlinx.coroutines.CoroutineScope

class WorkerEnvironment internal constructor(
    val context: Context,
    val launch: WorkerLaunch,
    val scope: CoroutineScope,
    val terminate: () -> Unit,
)

package com.github.asl.process

import android.content.Context
import com.github.asl.process.parcel.EmployeeLaunch
import kotlinx.coroutines.CoroutineScope

class EmployeeEnvironment internal constructor(
    val context: Context,
    val launch: EmployeeLaunch,
    val scope: CoroutineScope,
    val trades: TradeFactoryRegistry,
    val terminate: () -> Unit,
)

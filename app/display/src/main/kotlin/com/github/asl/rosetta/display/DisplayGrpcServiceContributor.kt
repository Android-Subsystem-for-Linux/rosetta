package com.github.asl.rosetta.display

import android.content.Context
import com.github.asl.process.Boss
import com.github.asl.rosetta.dashboard.DashboardServiceContributor
import com.google.auto.service.AutoService
import io.grpc.BindableService

/** Contributes `asl.dashboard.DisplayBridgeService` to the dashboard `GrpcJsbServer`. */
@AutoService(DashboardServiceContributor::class)
class DisplayGrpcServiceContributor : DashboardServiceContributor {
    override fun createServices(context: Context, boss: Boss): List<BindableService> =
        listOf(DisplayBridgeServiceImpl(boss))
}

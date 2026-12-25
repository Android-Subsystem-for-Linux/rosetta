package com.github.asl.rosetta.graphics

import com.github.asl.process.Supervisor
import com.github.asl.rosetta.dashboard.DashboardServiceContributor
import com.google.auto.service.AutoService
import io.grpc.BindableService

/** Contributes `asl.dashboard.DisplayBridgeService` to the dashboard `GrpcJsbServer`. */
@AutoService(DashboardServiceContributor::class)
class DisplayGrpcServiceContributor : DashboardServiceContributor {
    override fun createServices(supervisor: Supervisor): List<BindableService> =
        listOf(DisplayBridgeServiceImpl(supervisor))
}

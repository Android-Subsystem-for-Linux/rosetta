package com.github.asl.rosetta.display

import android.content.Context
import com.github.asl.grpcjsb.GrpcJsbServiceContributor
import com.github.asl.rosetta.dashboard.DashboardGrpcAttributes
import com.google.auto.service.AutoService
import io.grpc.Attributes
import io.grpc.BindableService

/** Contributes `asl.dashboard.DisplayBridgeService` to the dashboard `GrpcJsbServer`. */
@AutoService(GrpcJsbServiceContributor::class)
class DisplayGrpcServiceContributor : GrpcJsbServiceContributor {
    override fun createServices(context: Context, attributes: Attributes): List<BindableService> {
        val boss = attributes.get(DashboardGrpcAttributes.BOSS) ?: return emptyList()
        return listOf(DisplayBridgeServiceImpl(boss))
    }
}

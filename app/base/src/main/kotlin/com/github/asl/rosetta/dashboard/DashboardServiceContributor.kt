package com.github.asl.rosetta.dashboard

import com.github.asl.grpcjsb.GrpcJsbServiceSpi
import com.github.asl.process.Boss
import io.grpc.BindableService

/** Split APK SPI contributing gRPC services to the dashboard `GrpcJsbServer`. */
interface DashboardServiceContributor : GrpcJsbServiceSpi {
    fun createServices(boss: Boss): List<BindableService>
}

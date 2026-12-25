package com.github.asl.rosetta.dashboard

import com.github.asl.grpcjsb.GrpcJsbServiceSpi
import com.github.asl.process.Supervisor
import io.grpc.BindableService

/** Split APK SPI contributing gRPC services to the dashboard `GrpcJsbServer`. */
interface DashboardServiceContributor : GrpcJsbServiceSpi {
    fun createServices(supervisor: Supervisor): List<BindableService>
}

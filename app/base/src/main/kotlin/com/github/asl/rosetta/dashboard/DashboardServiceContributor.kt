package com.github.asl.rosetta.dashboard

import android.content.Context
import com.github.asl.grpcjsb.GrpcJsbServiceSpi
import com.github.asl.process.Boss
import io.grpc.BindableService

/** Split APK SPI contributing gRPC services to the dashboard `GrpcJsbServer`. */
interface DashboardServiceContributor : GrpcJsbServiceSpi {
    fun createServices(context: Context, boss: Boss): List<BindableService>
}

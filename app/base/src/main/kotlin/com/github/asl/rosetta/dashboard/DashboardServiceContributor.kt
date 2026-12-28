package com.github.asl.rosetta.dashboard

import android.net.Uri
import com.github.asl.grpcjsb.GrpcJsbServiceSpi
import com.github.asl.process.Supervisor
import io.grpc.BindableService

/** Split APK SPI contributing gRPC services to the dashboard `GrpcJsbServer`. */
interface DashboardServiceContributor : GrpcJsbServiceSpi {
    /** Host-provided capabilities passed to split dashboard gRPC contributors. */
    class HostContext(
        val supervisor: Supervisor,
        val pickDocument: suspend (mimeTypes: Array<String>) -> Uri?,
    )

    fun createServices(host: HostContext): List<BindableService>
}

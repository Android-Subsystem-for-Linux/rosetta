package com.github.asl.grpcjsb

import android.content.Context
import io.grpc.Attributes
import io.grpc.BindableService

/**
 * SPI implemented by optional Split APKs (via `@AutoService(GrpcJsbServiceContributor::class)`)
 * to register dynamic gRPC services on a [GrpcJsbServer] through [SplitGrpcJsbHandlerRegistry].
 */
interface GrpcJsbServiceContributor {
    fun createServices(context: Context, attributes: Attributes): List<BindableService>
}

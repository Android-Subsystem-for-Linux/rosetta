package com.github.asl.rosetta.dashboard

import com.github.asl.process.Boss
import io.grpc.Attributes

/** Well-known gRPC bridge attributes exposed to Split APK `GrpcJsbServiceContributor`s. */
object DashboardGrpcAttributes {
    val BOSS: Attributes.Key<Boss> = Attributes.Key.create("asl.dashboard.boss")
}

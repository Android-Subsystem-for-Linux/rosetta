package com.github.asl.grpcjsb

/**
 * Marker superinterface for Split APK gRPC service contributor SPIs discovered via
 * [SplitHandlerRegistry]. Callers define a strongly-typed subinterface carrying their own
 * domain dependencies and register implementations with `@AutoService`; R8 retains all
 * subinterfaces and their zero-arg implementations via `consumer-rules.pro`.
 */
interface GrpcJsbServiceSpi

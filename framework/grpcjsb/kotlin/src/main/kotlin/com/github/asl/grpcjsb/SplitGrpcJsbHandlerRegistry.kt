package com.github.asl.grpcjsb

import android.content.Context
import com.github.asl.foundation.SplitServiceCache
import io.grpc.Attributes
import io.grpc.BindableService
import io.grpc.HandlerRegistry
import io.grpc.ServerMethodDefinition
import io.grpc.ServerServiceDefinition

/**
 * Dynamic [HandlerRegistry] backed by [SplitServiceCache] that discovers
 * [GrpcJsbServiceContributor] implementations across installed Split APKs and refreshes on miss.
 */
class SplitGrpcJsbHandlerRegistry internal constructor(
    private val cache: SplitServiceCache<Snapshot>,
) : HandlerRegistry() {
    internal class Snapshot(
        val services: List<ServerServiceDefinition>,
        val methods: Map<String, ServerMethodDefinition<*, *>>,
    ) {
        companion object {
            fun fromServices(bindables: List<BindableService>): Snapshot {
                val definitions = bindables.map { it.bindService() }
                val methodMap = buildMap {
                    for (definition in definitions) {
                        for (method in definition.methods) {
                            put(method.methodDescriptor.fullMethodName, method)
                        }
                    }
                }
                return Snapshot(definitions, methodMap)
            }
        }
    }

    constructor(context: Context, attributes: Attributes = Attributes.EMPTY) : this(
        cache = SplitServiceCache.discover(
            context = context,
            service = GrpcJsbServiceContributor::class.java,
            transform = { contributors ->
                val appContext = context.applicationContext ?: context
                Snapshot.fromServices(
                    contributors.flatMap { it.createServices(appContext, attributes) },
                )
            },
        ),
    )

    override fun getServices(): List<ServerServiceDefinition> = cache.get(checkLive = true).services

    override fun lookupMethod(
        methodName: String,
        authority: String?,
    ): ServerMethodDefinition<*, *>? {
        val fastHit = cache.get(checkLive = false).methods[methodName]
        if (fastHit != null || !cache.supportsLiveRefresh) {
            return fastHit
        }
        return cache.get(checkLive = true).methods[methodName]
    }
}

package com.github.asl.grpcjsb

import android.content.Context
import com.github.asl.foundation.split.SplitServiceCache
import io.grpc.BindableService
import io.grpc.HandlerRegistry
import io.grpc.ServerMethodDefinition
import io.grpc.ServerServiceDefinition

/**
 * Dynamic [HandlerRegistry] backed by [SplitServiceCache] that discovers typed [GrpcJsbServiceSpi]
 * providers across installed Split APKs and refreshes on method lookup miss.
 */
class SplitHandlerRegistry internal constructor(
    private val cache: SplitServiceCache<ServiceMethodIndex>,
) : HandlerRegistry() {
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

    companion object {
        fun <T : GrpcJsbServiceSpi> discover(
            context: Context,
            service: Class<T>,
            bind: (T) -> List<BindableService>,
        ): SplitHandlerRegistry = SplitHandlerRegistry(
            cache = SplitServiceCache.discover(
                context = context,
                service = service,
                transform = { contributors ->
                    ServiceMethodIndex.fromBindables(contributors.flatMap(bind))
                },
            ),
        )
    }
}

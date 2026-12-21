package com.github.asl.grpcjsb

import io.grpc.BindableService
import io.grpc.ServerMethodDefinition
import io.grpc.ServerServiceDefinition

internal class ServiceMethodIndex(
    val services: List<ServerServiceDefinition>,
    val methods: Map<String, ServerMethodDefinition<*, *>>,
) {
    companion object {
        fun fromBindables(bindables: List<BindableService>): ServiceMethodIndex =
            fromDefinitions(bindables.map { it.bindService() })

        fun fromDefinitions(definitions: List<ServerServiceDefinition>): ServiceMethodIndex {
            val methodMap = LinkedHashMap<String, ServerMethodDefinition<*, *>>()
            for (definition in definitions) {
                for (method in definition.methods) {
                    val fullName = method.methodDescriptor.fullMethodName
                    val previous = methodMap.put(fullName, method)
                    check(previous == null) { "Duplicate gRPC method registration: $fullName" }
                }
            }
            return ServiceMethodIndex(definitions, methodMap)
        }
    }
}

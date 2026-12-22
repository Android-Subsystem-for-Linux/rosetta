package com.github.asl.process

import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.RoleKey
import kotlin.time.Duration
import kotlinx.serialization.KSerializer

/** Base [RoleFactory] for parameterless [RoleLaunchPolicy.SharedSingleton] roles. */
abstract class SingletonRoleFactory<Endpoint : Any>(
    final override val key: RoleKey,
    idleTimeout: Duration? = null,
) : RoleFactory<EmptyArgument, Endpoint> {
    final override val argumentsType: Class<EmptyArgument> = EmptyArgument::class.java
    final override val argumentsSerializer: KSerializer<EmptyArgument> = EmptyArgument.serializer()
    final override val launchPolicy: RoleLaunchPolicy<EmptyArgument> =
        RoleLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = idleTimeout)
}

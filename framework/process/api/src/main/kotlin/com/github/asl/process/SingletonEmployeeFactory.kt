package com.github.asl.process

import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.EmptyArgument
import kotlin.time.Duration

/**
 * Convenience [EmployeeFactory] base for on-demand shared-singleton [ManagedSessionService]
 * implementations with [EmptyArgument].
 */
abstract class SingletonEmployeeFactory(
    type: EmployeeType,
    idleTimeout: Duration? = null,
    serviceFactory: () -> ManagedSessionService,
) : EmployeeFactory<EmptyArgument>(
    type = type,
    argumentsType = EmptyArgument::class.java,
    argumentsSerializer = EmptyArgument.serializer(),
    launchPolicy = EmployeeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout),
    serviceFactory = serviceFactory,
)

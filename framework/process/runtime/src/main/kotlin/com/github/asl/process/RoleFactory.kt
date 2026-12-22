package com.github.asl.process

import android.os.IBinder
import android.os.Parcelable
import com.github.asl.parcel.process.RoleKey
import kotlinx.coroutines.CoroutineScope
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.Json

interface RoleFactory<Arguments : Parcelable, Endpoint : Any> {
    val key: RoleKey
    val argumentsType: Class<Arguments>
    val argumentsSerializer: KSerializer<Arguments>

    /** Lifecycle launch and reclamation policy for Employees of this role. */
    val launchPolicy: RoleLaunchPolicy<Arguments> get() = RoleLaunchPolicy.OnDemand

    fun create(arguments: Arguments, environment: EmployeeEnvironment): Role<Arguments, Endpoint>

    fun asBinder(endpoint: Endpoint, scope: CoroutineScope): IBinder

    /** Instantiates the role and binds its endpoint under the checked factory type boundary. */
    fun instantiateBound(
        arguments: Parcelable,
        environment: EmployeeEnvironment,
    ): Pair<Role<*, *>, IBinder> {
        val role = create(requireArguments(arguments), environment)
        return role to asBinder(role.endpoint, environment.scope)
    }

    fun encodeArguments(arguments: Parcelable): String = Json.encodeToString(
        argumentsSerializer,
        requireArguments(arguments),
    )

    fun decodeArguments(json: String): Arguments = Json.decodeFromString(argumentsSerializer, json)

    private fun requireArguments(arguments: Parcelable): Arguments {
        require(argumentsType.isInstance(arguments)) {
            "Expected ${argumentsType.name} for role ${key.value}, got ${arguments::class.java.name}"
        }
        return requireNotNull(argumentsType.cast(arguments))
    }
}

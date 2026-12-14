package com.github.rosetta.worker

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.worker.parcel.RoleKey
import kotlinx.coroutines.CoroutineScope
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.Json

interface RoleFactory<Arguments : Parcelable, Endpoint : Any> {
    val key: RoleKey
    val argumentsType: Class<Arguments>
    val argumentsSerializer: KSerializer<Arguments>

    /**
     * Non-null for a persistent role: Supervisor keeps one top-level Worker of it, named after
     * the role key, with these arguments, and restarts it with a growing delay when it dies.
     */
    val persistentArguments: Arguments? get() = null

    fun create(arguments: Arguments, environment: WorkerEnvironment): Role<Arguments, Endpoint>

    fun asClient(binder: IBinder): Endpoint

    fun asBinder(endpoint: Endpoint, scope: CoroutineScope): IBinder

    /** Instantiates the role and binds its endpoint under the checked factory type boundary. */
    fun instantiateBound(
        arguments: Parcelable,
        environment: WorkerEnvironment,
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

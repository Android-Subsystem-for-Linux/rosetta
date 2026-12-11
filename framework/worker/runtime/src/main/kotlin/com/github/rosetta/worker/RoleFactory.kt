package com.github.rosetta.worker

import android.os.IBinder
import android.os.IInterface
import android.os.Parcelable
import com.github.rosetta.worker.parcel.RoleKey
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.Json

interface RoleFactory<Arguments : Parcelable, Endpoint : IInterface> {
    val key: RoleKey
    val argumentsType: Class<Arguments>
    val argumentsSerializer: KSerializer<Arguments>

    /**
     * Non-null for a persistent role: Supervisor keeps one top-level Worker of it, named after
     * the role key, with these arguments, and restarts it with a growing delay when it dies.
     */
    val persistentArguments: Arguments? get() = null

    fun create(arguments: Arguments, environment: WorkerEnvironment): Role<Arguments, Endpoint>

    fun asInterface(binder: IBinder): Endpoint

    /** The checked bridge keeps type erasure confined to the creation boundary. */
    fun instantiate(arguments: Parcelable, environment: WorkerEnvironment): Role<*, *> =
        create(requireArguments(arguments), environment)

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

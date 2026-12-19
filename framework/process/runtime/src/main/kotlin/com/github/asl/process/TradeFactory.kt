package com.github.asl.process

import android.os.IBinder
import android.os.Parcelable
import com.github.asl.parcel.process.TradeKey
import kotlinx.coroutines.CoroutineScope
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.Json

interface TradeFactory<Arguments : Parcelable, Endpoint : Any> {
    val key: TradeKey
    val argumentsType: Class<Arguments>
    val argumentsSerializer: KSerializer<Arguments>

    /**
     * Non-null for a persistent trade: Boss keeps one top-level Employee of it, named after
     * the trade key, with these arguments, and restarts it with a growing delay when it dies.
     */
    val persistentArguments: Arguments? get() = null

    /**
     * Non-null for an on-demand shared top-level trade: Boss does not start it at boot, and
     * instead spawns a single top-level Employee named after [key] when an Employee requests it
     * via [EmployeeHost.ensureSingleton].
     */
    val singletonArguments: Arguments? get() = null

    fun create(arguments: Arguments, environment: EmployeeEnvironment): Trade<Arguments, Endpoint>

    fun asClient(binder: IBinder): Endpoint

    fun asBinder(endpoint: Endpoint, scope: CoroutineScope): IBinder

    /** Instantiates the trade and binds its endpoint under the checked factory type boundary. */
    fun instantiateBound(
        arguments: Parcelable,
        environment: EmployeeEnvironment,
    ): Pair<Trade<*, *>, IBinder> {
        val trade = create(requireArguments(arguments), environment)
        return trade to asBinder(trade.endpoint, environment.scope)
    }

    fun encodeArguments(arguments: Parcelable): String = Json.encodeToString(
        argumentsSerializer,
        requireArguments(arguments),
    )

    fun decodeArguments(json: String): Arguments = Json.decodeFromString(argumentsSerializer, json)

    private fun requireArguments(arguments: Parcelable): Arguments {
        require(argumentsType.isInstance(arguments)) {
            "Expected ${argumentsType.name} for trade ${key.value}, got ${arguments::class.java.name}"
        }
        return requireNotNull(argumentsType.cast(arguments))
    }
}

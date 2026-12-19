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

    /** Lifecycle launch and reclamation policy for Employees of this trade. */
    val launchPolicy: TradeLaunchPolicy<Arguments> get() = TradeLaunchPolicy.OnDemand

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

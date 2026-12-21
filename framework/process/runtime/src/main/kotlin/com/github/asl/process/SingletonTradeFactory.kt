package com.github.asl.process

import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import kotlin.time.Duration
import kotlinx.serialization.KSerializer

/** Base [TradeFactory] for parameterless [TradeLaunchPolicy.SharedSingleton] trades. */
abstract class SingletonTradeFactory<Endpoint : Any>(
    final override val key: TradeKey,
    idleTimeout: Duration? = null,
) : TradeFactory<EmptyArgument, Endpoint> {
    final override val argumentsType: Class<EmptyArgument> = EmptyArgument::class.java
    final override val argumentsSerializer: KSerializer<EmptyArgument> = EmptyArgument.serializer()
    final override val launchPolicy: TradeLaunchPolicy<EmptyArgument> =
        TradeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = idleTimeout)
}

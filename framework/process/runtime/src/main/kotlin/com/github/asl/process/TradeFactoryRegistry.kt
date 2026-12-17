package com.github.asl.process

import android.content.Context
import com.github.asl.foundation.ApkServiceLoader
import com.github.asl.parcel.process.TradeKey

class TradeFactoryRegistry(factories: Iterable<TradeFactory<*, *>>) {
    private val factories: Map<TradeKey, TradeFactory<*, *>> = buildMap {
        factories.forEach { factory ->
            check(put(factory.key, factory) == null) {
                "Duplicate TradeFactory: ${factory.key.value}"
            }
        }
    }
    private val byType: Map<Class<*>, TradeFactory<*, *>> =
        this.factories.values.associateBy { it.javaClass }

    fun find(key: TradeKey): TradeFactory<*, *>? = factories[key]

    fun get(key: TradeKey): TradeFactory<*, *> =
        requireNotNull(factories[key]) { "Unknown trade: ${key.value}" }

    fun <Factory : TradeFactory<*, *>> get(type: Class<Factory>): Factory = requireNotNull(
        type.cast(
            requireNotNull(byType[type]) {
                "Unregistered factory: ${type.name}"
            },
        ),
    )

    fun keys(): Set<TradeKey> = factories.keys

    companion object {
        fun discover(context: Context): TradeFactoryRegistry =
            TradeFactoryRegistry(ApkServiceLoader.load(context, TradeFactory::class.java))
    }
}

package com.github.asl.process

import android.content.Context
import com.github.asl.foundation.split.SplitServiceCache
import com.github.asl.parcel.process.TradeKey

/**
 * Registry of SPI-contributed [TradeFactory] implementations. Uses an in-memory split fingerprint
 * check on the hot lookup path and falls back to live PackageManager inspection on cache misses or
 * [keys] enumeration so dynamically installed Split APKs become visible without process restart.
 */
class TradeFactoryRegistry private constructor(private val cache: SplitServiceCache<Index>) {
    private class Index(
        val factories: Map<TradeKey, TradeFactory<*, *>>,
        val byType: Map<Class<*>, TradeFactory<*, *>>,
    )

    constructor(factories: Iterable<TradeFactory<*, *>>) : this(
        SplitServiceCache.static(buildIndex(factories)),
    )

    internal constructor(
        inMemoryFingerprint: () -> String,
        liveFingerprint: () -> String,
        loader: () -> Iterable<TradeFactory<*, *>>,
    ) : this(
        SplitServiceCache.dynamic(
            inMemoryFingerprint = inMemoryFingerprint,
            liveFingerprint = liveFingerprint,
            loader = { buildIndex(loader()) },
        ),
    )

    fun find(key: TradeKey): TradeFactory<*, *>? {
        cache.get(checkLive = false).factories[key]?.let { return it }
        return if (cache.supportsLiveRefresh) cache.get(checkLive = true).factories[key] else null
    }

    fun get(key: TradeKey): TradeFactory<*, *> =
        requireNotNull(find(key)) { "Unknown trade: ${key.value}" }

    fun <Factory : TradeFactory<*, *>> get(type: Class<Factory>): Factory {
        val match = cache.get(checkLive = false).byType[type] ?: if (cache.supportsLiveRefresh) {
            cache.get(checkLive = true).byType[type]
        } else {
            null
        }
        return requireNotNull(
            type.cast(requireNotNull(match) { "Unregistered factory: ${type.name}" }),
        )
    }

    fun keys(): Set<TradeKey> = cache.get(checkLive = true).factories.keys

    companion object {
        fun discover(context: Context): TradeFactoryRegistry = TradeFactoryRegistry(
            SplitServiceCache.discover(context, TradeFactory::class.java, ::buildIndex),
        )

        private fun buildIndex(factories: Iterable<TradeFactory<*, *>>): Index {
            val map = buildMap {
                factories.forEach { factory ->
                    check(put(factory.key, factory) == null) {
                        "Duplicate TradeFactory: ${factory.key.value}"
                    }
                }
            }
            return Index(factories = map, byType = map.values.associateBy { it.javaClass })
        }
    }
}

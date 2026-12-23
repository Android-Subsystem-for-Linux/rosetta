package com.github.asl.process

import com.github.asl.foundation.split.SplitServiceCache
import com.github.asl.parcel.process.RoleKey

/**
 * Registry of SPI-contributed [RoleFactory] implementations. Uses an in-memory split fingerprint
 * check on the hot lookup path and falls back to live PackageManager inspection on cache misses or
 * [keys] enumeration so dynamically installed Split APKs become visible without process restart.
 */
class RoleFactoryRegistry private constructor(private val cache: SplitServiceCache<Index>) {
    private class Index(
        val factories: Map<RoleKey, RoleFactory<*, *>>,
        val byType: Map<Class<*>, RoleFactory<*, *>>,
    )

    constructor(factories: Iterable<RoleFactory<*, *>>) : this(
        SplitServiceCache.static(buildIndex(factories)),
    )

    internal constructor(
        inMemoryFingerprint: () -> String,
        liveFingerprint: () -> String,
        loader: () -> Iterable<RoleFactory<*, *>>,
    ) : this(
        SplitServiceCache.dynamic(
            inMemoryFingerprint = inMemoryFingerprint,
            liveFingerprint = liveFingerprint,
            loader = { buildIndex(loader()) },
        ),
    )

    fun find(key: RoleKey): RoleFactory<*, *>? {
        cache.get(checkLive = false).factories[key]?.let { return it }
        return if (cache.supportsLiveRefresh) cache.get(checkLive = true).factories[key] else null
    }

    fun get(key: RoleKey): RoleFactory<*, *> =
        requireNotNull(find(key)) { "Unknown role: ${key.value}" }

    fun <Factory : RoleFactory<*, *>> get(type: Class<Factory>): Factory {
        val match = cache.get(checkLive = false).byType[type] ?: if (cache.supportsLiveRefresh) {
            cache.get(checkLive = true).byType[type]
        } else {
            null
        }
        return requireNotNull(
            type.cast(requireNotNull(match) { "Unregistered factory: ${type.name}" }),
        )
    }

    fun keys(): Set<RoleKey> = cache.get(checkLive = true).factories.keys

    companion object {
        val shared: RoleFactoryRegistry by lazy { discover() }

        fun discover(): RoleFactoryRegistry = RoleFactoryRegistry(
            SplitServiceCache.discover(RoleFactory::class.java, ::buildIndex),
        )

        private fun buildIndex(factories: Iterable<RoleFactory<*, *>>): Index {
            val map = buildMap {
                factories.forEach { factory ->
                    check(put(factory.key, factory) == null) {
                        "Duplicate RoleFactory: ${factory.key.value}"
                    }
                }
            }
            return Index(factories = map, byType = map.values.associateBy { it.javaClass })
        }
    }
}

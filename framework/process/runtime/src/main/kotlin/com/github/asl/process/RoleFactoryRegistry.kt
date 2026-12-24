package com.github.asl.process

import com.github.asl.foundation.split.SplitServiceCache
import com.github.asl.parcel.process.RoleKey

/**
 * Registry of SPI-contributed [RoleFactory] implementations. Uses an in-memory split fingerprint
 * check on the hot lookup path and falls back to live PackageManager inspection on cache misses or
 * [keys] enumeration so dynamically installed Split APKs become visible without process restart.
 */
class RoleFactoryRegistry private constructor(
    private val cache: SplitServiceCache<Map<RoleKey, RoleFactory<*, *>>>,
) {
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
        cache.get(checkLive = false)[key]?.let { return it }
        return if (cache.supportsLiveRefresh) cache.get(checkLive = true)[key] else null
    }

    fun get(key: RoleKey): RoleFactory<*, *> =
        requireNotNull(find(key)) { "Unknown role: ${key.value}" }

    fun keys(): Set<RoleKey> = cache.get(checkLive = true).keys

    companion object {
        val shared: RoleFactoryRegistry by lazy { discover() }

        fun discover(): RoleFactoryRegistry = RoleFactoryRegistry(
            SplitServiceCache.discover(RoleFactory::class.java, ::buildIndex),
        )

        private fun buildIndex(
            factories: Iterable<RoleFactory<*, *>>,
        ): Map<RoleKey, RoleFactory<*, *>> = buildMap {
            factories.forEach { factory ->
                check(put(factory.key, factory) == null) {
                    "Duplicate RoleFactory: ${factory.key.value}"
                }
            }
        }
    }
}

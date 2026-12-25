package com.github.asl.process

import com.github.asl.foundation.split.SplitServiceCache
import com.github.asl.parcel.process.EmployeeType

/**
 * Registry of SPI-contributed [EmployeeFactory] implementations. Uses an in-memory split
 * fingerprint check on the hot lookup path and falls back to live PackageManager inspection on
 * cache misses or [types] enumeration so dynamically installed Split APKs become visible without
 * process restart.
 */
class EmployeeFactoryRegistry private constructor(
    private val cache: SplitServiceCache<Map<EmployeeType, EmployeeFactory<*>>>,
) {
    internal constructor(
        inMemoryFingerprint: () -> String,
        liveFingerprint: () -> String,
        loader: () -> Iterable<EmployeeFactory<*>>,
    ) : this(
        SplitServiceCache.dynamic(
            inMemoryFingerprint = inMemoryFingerprint,
            liveFingerprint = liveFingerprint,
            loader = { buildIndex(loader()) },
        ),
    )

    fun find(type: EmployeeType): EmployeeFactory<*>? {
        cache.get(checkLive = false)[type]?.let { return it }
        return if (cache.supportsLiveRefresh) cache.get(checkLive = true)[type] else null
    }

    fun get(type: EmployeeType): EmployeeFactory<*> =
        requireNotNull(find(type)) { "Unknown employee type: ${type.value}" }

    fun types(): Set<EmployeeType> = cache.get(checkLive = true).keys

    companion object {
        fun discover(): EmployeeFactoryRegistry = EmployeeFactoryRegistry(
            SplitServiceCache.discover(EmployeeFactory::class.java, ::buildIndex),
        )

        private fun buildIndex(
            factories: Iterable<EmployeeFactory<*>>,
        ): Map<EmployeeType, EmployeeFactory<*>> = buildMap {
            factories.forEach { factory ->
                check(put(factory.type, factory) == null) {
                    "Duplicate EmployeeFactory: ${factory.type.value}"
                }
            }
        }
    }
}

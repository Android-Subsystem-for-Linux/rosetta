package com.github.asl.process

import android.content.Context
import com.github.asl.foundation.ApkServiceLoader
import com.github.asl.parcel.process.TradeKey

/**
 * Registry of SPI-contributed [TradeFactory] implementations. Uses an in-memory split fingerprint
 * check on the hot lookup path and falls back to live PackageManager inspection on cache misses or
 * [keys] enumeration so dynamically installed Split APKs become visible without process restart.
 */
class TradeFactoryRegistry private constructor(
    private val inMemoryFingerprint: (() -> String)?,
    private val liveFingerprint: (() -> String)?,
    private val loader: (() -> Iterable<TradeFactory<*, *>>)?,
    initialInMemoryFingerprint: String,
    initialLiveFingerprint: String,
    initialFactories: Iterable<TradeFactory<*, *>>,
) {
    private class Snapshot(
        val inMemoryFingerprint: String,
        val liveFingerprint: String,
        val factories: Map<TradeKey, TradeFactory<*, *>>,
        val byType: Map<Class<*>, TradeFactory<*, *>>,
    )

    private val lock = Any()

    @Volatile
    private var snapshot = buildSnapshot(
        inMemoryFingerprint = initialInMemoryFingerprint,
        liveFingerprint = initialLiveFingerprint,
        factories = initialFactories,
    )

    constructor(factories: Iterable<TradeFactory<*, *>>) : this(
        inMemoryFingerprint = null,
        liveFingerprint = null,
        loader = null,
        initialInMemoryFingerprint = "",
        initialLiveFingerprint = "",
        initialFactories = factories,
    )

    internal constructor(
        inMemoryFingerprint: () -> String,
        liveFingerprint: () -> String,
        loader: () -> Iterable<TradeFactory<*, *>>,
    ) : this(
        inMemoryFingerprint = inMemoryFingerprint,
        liveFingerprint = liveFingerprint,
        loader = loader,
        initialInMemoryFingerprint = inMemoryFingerprint(),
        initialLiveFingerprint = liveFingerprint(),
        initialFactories = loader(),
    )

    fun find(key: TradeKey): TradeFactory<*, *>? {
        val current = currentSnapshot(checkLive = false)
        current.factories[key]?.let { return it }
        if (liveFingerprint == null) return null
        return currentSnapshot(checkLive = true).factories[key]
    }

    fun get(key: TradeKey): TradeFactory<*, *> =
        requireNotNull(find(key)) { "Unknown trade: ${key.value}" }

    fun <Factory : TradeFactory<*, *>> get(type: Class<Factory>): Factory {
        val current = currentSnapshot(checkLive = false)
        val match = current.byType[type] ?: if (liveFingerprint != null) {
            currentSnapshot(checkLive = true).byType[type]
        } else {
            null
        }
        return requireNotNull(
            type.cast(
                requireNotNull(match) { "Unregistered factory: ${type.name}" },
            ),
        )
    }

    fun keys(): Set<TradeKey> = currentSnapshot(checkLive = true).factories.keys

    private fun currentSnapshot(checkLive: Boolean): Snapshot {
        val memFpProvider = inMemoryFingerprint ?: return snapshot
        val liveFpProvider = liveFingerprint ?: return snapshot
        val reload = loader ?: return snapshot
        val memFp = memFpProvider()
        val current = snapshot
        if (!checkLive && current.inMemoryFingerprint == memFp) return current
        val liveFp = if (checkLive || current.inMemoryFingerprint != memFp) {
            liveFpProvider()
        } else {
            current.liveFingerprint
        }
        if (current.inMemoryFingerprint == memFp && current.liveFingerprint == liveFp) {
            return current
        }
        return synchronized(lock) {
            val latest = snapshot
            if (latest.inMemoryFingerprint == memFp && latest.liveFingerprint == liveFp) {
                latest
            } else {
                val updated = buildSnapshot(
                    inMemoryFingerprint = memFp,
                    liveFingerprint = liveFp,
                    factories = reload(),
                )
                snapshot = updated
                updated
            }
        }
    }

    companion object {
        fun discover(context: Context): TradeFactoryRegistry {
            val appContext = context.applicationContext ?: context
            return TradeFactoryRegistry(
                inMemoryFingerprint = { ApkServiceLoader.inMemorySplitFingerprint(appContext) },
                liveFingerprint = { ApkServiceLoader.splitFingerprint(appContext) },
                loader = { ApkServiceLoader.load(appContext, TradeFactory::class.java) },
            )
        }

        private fun buildSnapshot(
            inMemoryFingerprint: String,
            liveFingerprint: String,
            factories: Iterable<TradeFactory<*, *>>,
        ): Snapshot {
            val map = buildMap {
                factories.forEach { factory ->
                    check(put(factory.key, factory) == null) {
                        "Duplicate TradeFactory: ${factory.key.value}"
                    }
                }
            }
            return Snapshot(
                inMemoryFingerprint = inMemoryFingerprint,
                liveFingerprint = liveFingerprint,
                factories = map,
                byType = map.values.associateBy { it.javaClass },
            )
        }
    }
}

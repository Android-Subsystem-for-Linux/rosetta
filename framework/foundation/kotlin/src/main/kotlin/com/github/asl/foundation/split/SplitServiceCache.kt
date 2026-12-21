package com.github.asl.foundation.split

import android.content.Context

/**
 * Thread-safe snapshot cache that invalidates and reloads when installed Split APKs change.
 * Supports cheap in-memory fingerprint checks on hot paths and live PackageManager checks on misses.
 */
class SplitServiceCache<T : Any> private constructor(
    private val inMemoryFingerprint: (() -> String)?,
    private val liveFingerprint: (() -> String)?,
    private val loader: (() -> T)?,
    initialInMemory: String,
    initialLive: String,
    initialValue: T,
) {
    private class Snapshot<T>(val inMemory: String, val live: String, val value: T)

    private val lock = Any()

    @Volatile
    private var snapshot = Snapshot(initialInMemory, initialLive, initialValue)

    val supportsLiveRefresh: Boolean get() = liveFingerprint != null

    fun get(checkLive: Boolean = false): T {
        val memProvider = inMemoryFingerprint ?: return snapshot.value
        val liveProvider = liveFingerprint ?: return snapshot.value
        val reload = loader ?: return snapshot.value
        val memFp = memProvider()
        val current = snapshot
        if (!checkLive && current.inMemory == memFp) return current.value
        val liveFp = if (checkLive || current.inMemory != memFp) liveProvider() else current.live
        if (current.inMemory == memFp && current.live == liveFp) return current.value
        return synchronized(lock) {
            val latest = snapshot
            if (latest.inMemory == memFp && latest.live == liveFp) {
                latest.value
            } else {
                Snapshot(memFp, liveFp, reload()).also { snapshot = it }.value
            }
        }
    }

    companion object {
        fun <T : Any> static(value: T): SplitServiceCache<T> =
            SplitServiceCache(null, null, null, "", "", value)

        fun <T : Any> dynamic(
            inMemoryFingerprint: () -> String,
            liveFingerprint: () -> String = inMemoryFingerprint,
            loader: () -> T,
        ): SplitServiceCache<T> = SplitServiceCache(
            inMemoryFingerprint = inMemoryFingerprint,
            liveFingerprint = liveFingerprint,
            loader = loader,
            initialInMemory = inMemoryFingerprint(),
            initialLive = liveFingerprint(),
            initialValue = loader(),
        )

        fun <S : Any, T : Any> discover(
            context: Context,
            service: Class<S>,
            transform: (List<S>) -> T,
        ): SplitServiceCache<T> {
            val appContext = context.applicationContext ?: context
            return dynamic(
                inMemoryFingerprint = { ApkServiceLoader.inMemorySplitFingerprint(appContext) },
                liveFingerprint = { ApkServiceLoader.splitFingerprint(appContext) },
                loader = { transform(ApkServiceLoader.load(appContext, service)) },
            )
        }
    }
}

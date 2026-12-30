package com.github.asl.foundation.os

import android.annotation.SuppressLint
import android.app.Application
import android.content.Context
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.res.AssetFileDescriptor
import android.content.res.Resources
import android.util.Log
import android.view.inspector.WindowInspector
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.util.concurrent.atomic.AtomicReference

/**
 * Process-wide [Application] locator and Split APK package-context coordinator.
 *
 * Maintains a single fingerprint-keyed [Context.createPackageContext] cache for [application] so
 * hot-installed Split APKs are observed with zero hot-path PackageManager IPC and without
 * recreating `ContextImpl`/`AssetManager` on repeated lookups.
 *
 * The refreshed package context is neither an [Application] nor an `Activity` context (it does not
 * refresh `ClassLoader` or carry UI themes/windows) and is strictly for `AssetManager`/`Resources`.
 */
object ProcessContext {
    private const val TAG = "ProcessContext"

    val application: Application by lazy(LazyThreadSafetyMode.PUBLICATION) {
        resolveApplication()
    }

    private val packageCache = PackageContextCache(
        // Short-circuit on `it is Application` so non-Application test wrappers never trigger
        // ActivityThread reflection.
        isProcessApplication = { it is Application && it === application },
    )

    /** Queries [PackageManager] for live [ApplicationInfo], falling back to in-memory info. */
    fun liveApplicationInfo(context: Context = application): ApplicationInfo? {
        val pm = context.packageManager
        val pkg = context.packageName
        if (pm != null && pkg != null) {
            try {
                return pm.getApplicationInfo(pkg, 0)
            } catch (_: PackageManager.NameNotFoundException) {
                // Fall through to context.applicationInfo.
            }
        }
        return context.applicationInfo
    }

    /** In-memory APK/Split fingerprint without Binder IPC to [PackageManager]. */
    fun inMemorySplitFingerprint(): String = formatFingerprint(application.applicationInfo)

    /** Live APK/Split fingerprint queried from [PackageManager]. */
    fun splitFingerprint(): String = formatFingerprint(liveApplicationInfo(application))

    /**
     * Returns a [Context] whose `AssetManager`/`Resources` reflect the latest installed Split APKs.
     * For [application], caches the refreshed context per `(inMemory, live)` fingerprint pair.
     */
    fun freshPackageContext(context: Context = application): Context =
        packageCache.freshPackageContext(context)

    /** Validates a relative APK asset path (no empty, `.`, `..`, or NUL segments). */
    fun validateAssetName(name: String) {
        require(
            '\u0000' !in name && name.split('/').all {
                it.isNotEmpty() && it != "." && it != ".."
            },
        ) {
            "Invalid asset name: $name"
        }
    }

    /**
     * Opens an APK/Split asset stream with zero hot-path PM IPC, refreshing once on
     * [FileNotFoundException] when installed splits changed.
     */
    @Throws(IOException::class)
    fun openAsset(assetName: String, context: Context = application): InputStream {
        validateAssetName(assetName)
        return packageCache.withRefreshOn<FileNotFoundException, _>(context) {
            it.assets.open(assetName)
        }
    }

    /**
     * Opens an uncompressed `ZIP_STORED` APK/Split asset FD with zero hot-path PM IPC, refreshing
     * once on [FileNotFoundException] when installed splits changed.
     */
    @Throws(IOException::class)
    fun openAssetFd(assetName: String, context: Context = application): AssetFileDescriptor {
        validateAssetName(assetName)
        return packageCache.withRefreshOn<FileNotFoundException, _>(context) {
            it.assets.openFd(assetName)
        }
    }

    /**
     * Accesses Split-owned resources (e.g. `getString`) with zero hot-path PM IPC, refreshing once
     * on [Resources.NotFoundException] when installed splits changed.
     */
    fun <T> withFreshResources(context: Context = application, block: (Context) -> T): T =
        packageCache.withRefreshOn<Resources.NotFoundException, _>(context, block)

    @SuppressLint("PrivateApi", "DiscouragedPrivateApi")
    private fun resolveApplication(): Application {
        val fromWindow = WindowInspector.getGlobalWindowViews()
            .firstOrNull()
            ?.context
            ?.applicationContext as? Application
        val resolved = fromWindow ?: Class.forName("android.app.ActivityThread")
            .getMethod("currentApplication")
            .invoke(null) as? Application
        return checkNotNull(resolved) {
            "Application is not yet initialized in this process"
        }
    }

    /** Deterministic fingerprint of base + sorted split APK paths from [info]. */
    fun formatFingerprint(info: ApplicationInfo?): String {
        if (info == null) return ""
        val source = info.sourceDir.orEmpty()
        val splits = info.splitSourceDirs
        if (splits.isNullOrEmpty()) return source
        return (listOf(source) + splits.sorted()).joinToString("\u0000")
    }

    internal class PackageContextCache(
        private val isProcessApplication: (Context) -> Boolean,
        private val liveInfo: (Context) -> ApplicationInfo? = ::liveApplicationInfo,
    ) {
        private class CachedEntry(
            val inMemoryFingerprint: String,
            val liveFingerprint: String,
            val context: Context,
        )

        private val refreshLock = Any()
        private val cached = AtomicReference<CachedEntry?>(null)

        fun currentContext(context: Context): Context {
            if (!isProcessApplication(context)) return context
            val entry = cached.get() ?: return context
            if (entry.inMemoryFingerprint == formatFingerprint(context.applicationInfo)) {
                return entry.context
            }
            // LoadedApk caught up; CAS-evict so we never clobber a concurrent refresh.
            cached.compareAndSet(entry, null)
            return context
        }

        fun freshPackageContext(context: Context): Context {
            if (isProcessApplication(context)) return freshProcessContext(context)
            val inMem = formatFingerprint(context.applicationInfo)
            val live = formatFingerprint(liveInfo(context))
            return if (inMem == live) context else createFresh(context)
        }

        inline fun <reified E : Exception, T> withRefreshOn(
            context: Context,
            block: (Context) -> T,
        ): T {
            val initial = currentContext(context)
            return try {
                block(initial)
            } catch (error: Exception) {
                if (error !is E) throw error
                val refreshed = freshPackageContext(context)
                if (refreshed === initial) throw error
                block(refreshed)
            }
        }

        private fun freshProcessContext(app: Context): Context = synchronized(refreshLock) {
            val inMem = formatFingerprint(app.applicationInfo)
            val live = formatFingerprint(liveInfo(app))
            if (inMem == live) {
                cached.set(null)
                return@synchronized app
            }
            cached.get()?.let { entry ->
                if (entry.inMemoryFingerprint == inMem && entry.liveFingerprint == live) {
                    return@synchronized entry.context
                }
            }
            val created = createFresh(app)
            cached.set(if (created !== app) CachedEntry(inMem, live, created) else null)
            created
        }

        private fun createFresh(context: Context): Context {
            val pkg = context.packageName ?: return context
            return try {
                context.createPackageContext(pkg, 0)
            } catch (error: PackageManager.NameNotFoundException) {
                Log.w(TAG, "createPackageContext failed for $pkg; keeping existing context", error)
                context
            }
        }
    }
}

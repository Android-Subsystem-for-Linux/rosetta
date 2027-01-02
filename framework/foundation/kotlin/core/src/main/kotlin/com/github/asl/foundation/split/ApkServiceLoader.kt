package com.github.asl.foundation.split

import android.content.Context
import android.util.Log
import com.github.asl.foundation.io.openNonAsset
import com.github.asl.foundation.os.ProcessContext
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.lang.reflect.Constructor
import java.lang.reflect.InvocationTargetException
import java.lang.reflect.Modifier
import java.util.ServiceConfigurationError

/**
 * Loads Java SPI providers across both classic `META-INF/services/<fqcn>` entries (base / fat APK /
 * JVM tests) and per-feature `assets/asl-services/<module>/<fqcn>` entries (Split APKs),
 * deduplicating provider class names before instantiation.
 */
object ApkServiceLoader {
    private const val TAG = "ApkServiceLoader"
    private const val META_INF_SERVICES_PREFIX = "META-INF/services/"
    private const val SPLIT_SERVICES_DIR = "asl-services"

    fun <Service : Any> load(
        service: Class<Service>,
        classLoader: ClassLoader? = service.classLoader,
    ): List<Service> {
        val app = ProcessContext.application
        val effectiveLoader = classLoader ?: ClassLoader.getSystemClassLoader()
        val isAppLoader = classLoader != null &&
            classLoader === app.classLoader &&
            service.classLoader === classLoader
        val metaPath = "$META_INF_SERVICES_PREFIX${service.name}"
        val assetContext = if (isAppLoader) ProcessContext.freshPackageContext() else null
        val hasSplits = !assetContext?.applicationInfo?.splitSourceDirs.isNullOrEmpty()
        // When freshPackageContext() returns a separate ContextImpl, PackageManager already sees a
        // hot-installed Split whose DEX may not yet be attached to app.classLoader.
        val skipUnloadedSplitProviders = assetContext != null && assetContext !== app

        return loadFromSources(
            service = service,
            classLoader = effectiveLoader,
            metaInfStreams = {
                openMetaInfStreams(
                    assetContext = assetContext,
                    metaPath = metaPath,
                    classLoader = effectiveLoader,
                    useOpenNonAsset = isAppLoader && !hasSplits,
                )
            },
            splitModules = {
                assetContext?.assets?.list(SPLIT_SERVICES_DIR)?.toList().orEmpty()
            },
            openSplitStream = { module, serviceName ->
                if (assetContext == null) {
                    null
                } else {
                    try {
                        assetContext.assets?.open("$SPLIT_SERVICES_DIR/$module/$serviceName")
                    } catch (_: FileNotFoundException) {
                        null
                    }
                }
            },
            skipUnloadedSplitProviders = skipUnloadedSplitProviders,
        )
    }

    internal fun <Service : Any> loadFromSources(
        service: Class<Service>,
        classLoader: ClassLoader,
        metaInfStreams: () -> List<InputStream>,
        splitModules: () -> List<String>,
        openSplitStream: (module: String, serviceName: String) -> InputStream?,
        skipUnloadedSplitProviders: Boolean = false,
    ): List<Service> {
        val metaProviderNames = LinkedHashSet<String>()
        val streams = metaInfStreams()
        try {
            for (stream in streams) {
                readProviderNames(stream, metaProviderNames)
            }
        } finally {
            closeQuietly(streams)
        }

        val splitOnlyProviderNames = LinkedHashSet<String>()
        for (module in splitModules().sorted()) {
            val stream = openSplitStream(module, service.name) ?: continue
            readProviderNames(stream, splitOnlyProviderNames)
        }
        splitOnlyProviderNames.removeAll(metaProviderNames)

        // Resolve all providers before running constructors so a broken entry fails cleanly
        // without partially executing earlier constructors.
        val constructors = ArrayList<Constructor<out Service>>(
            metaProviderNames.size + splitOnlyProviderNames.size,
        )
        for (name in metaProviderNames) {
            constructors.add(resolveConstructor(name, service, classLoader))
        }
        for (name in splitOnlyProviderNames) {
            try {
                constructors.add(resolveConstructor(name, service, classLoader))
            } catch (error: ServiceConfigurationError) {
                if (skipUnloadedSplitProviders && error.cause is ClassNotFoundException) {
                    Log.w(
                        TAG,
                        "Skipping pending Split provider $name for ${service.name} " +
                            "until ClassLoader refreshes",
                    )
                    continue
                }
                throw error
            }
        }

        return constructors.map { constructor ->
            try {
                constructor.newInstance()
            } catch (error: ReflectiveOperationException) {
                throw ServiceConfigurationError(
                    "Could not instantiate ${constructor.declaringClass.name} for ${service.name}",
                    (error as? InvocationTargetException)?.targetException ?: error,
                )
            }
        }
    }

    private fun <Service : Any> resolveConstructor(
        name: String,
        service: Class<Service>,
        classLoader: ClassLoader,
    ): Constructor<out Service> = try {
        val provider = Class.forName(name, false, classLoader).asSubclass(service)
        if (!Modifier.isPublic(provider.modifiers)) {
            throw IllegalAccessException("SPI provider $name is not public")
        }
        provider.getConstructor()
    } catch (error: ReflectiveOperationException) {
        throw ServiceConfigurationError(
            "Could not resolve $name for ${service.name}",
            error,
        )
    } catch (error: ClassCastException) {
        throw ServiceConfigurationError(
            "Provider $name does not implement ${service.name}",
            error,
        )
    }

    private fun openMetaInfStreams(
        assetContext: Context?,
        metaPath: String,
        classLoader: ClassLoader,
        useOpenNonAsset: Boolean,
    ): List<InputStream> {
        if (useOpenNonAsset && assetContext != null) {
            try {
                return listOf(openNonAsset(assetContext, metaPath))
            } catch (_: FileNotFoundException) {
                return emptyList()
            } catch (error: IOException) {
                if (Log.isLoggable(TAG, Log.DEBUG)) {
                    Log.d(
                        TAG,
                        "openNonAsset failed for $metaPath; falling back to ClassLoader",
                        error,
                    )
                }
            } catch (error: SecurityException) {
                if (Log.isLoggable(TAG, Log.DEBUG)) {
                    Log.d(
                        TAG,
                        "openNonAsset denied for $metaPath; falling back to ClassLoader",
                        error,
                    )
                }
            }
        }
        val urls = classLoader.getResources(metaPath)
        val streams = ArrayList<InputStream>()
        try {
            while (urls.hasMoreElements()) {
                streams.add(urls.nextElement().openStream())
            }
        } catch (error: Throwable) {
            closeQuietly(streams)
            throw error
        }
        return streams
    }

    private fun closeQuietly(streams: List<InputStream>) {
        for (stream in streams) {
            try {
                stream.close()
            } catch (_: IOException) {
                // Ignore secondary close failure.
            }
        }
    }

    private fun readProviderNames(stream: InputStream, into: MutableSet<String>) {
        stream.bufferedReader(Charsets.UTF_8).useLines { lines ->
            lines.map { it.substringBefore('#').trim { ch -> ch <= ' ' } }
                .filter { it.isNotEmpty() }
                .forEach(into::add)
        }
    }
}

package com.github.asl.foundation.split

import android.content.Context
import android.util.Log
import com.github.asl.foundation.io.openNonAsset
import com.github.asl.foundation.os.ProcessContext
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.lang.reflect.InvocationTargetException
import java.lang.reflect.Modifier
import java.util.ServiceConfigurationError

/**
 * Loads Java SPI providers across both classic `META-INF/services/<fqcn>` entries (base / fat APK /
 * JVM tests) and per-feature `assets/asl-services/<module>/<fqcn>` entries (Split APKs), deduplicating
 * provider class names before instantiation.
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
        val assetContext = ProcessContext.freshPackageContext()
        val effectiveLoader = classLoader ?: ClassLoader.getSystemClassLoader()
        val isAppLoader = classLoader != null &&
            classLoader === app.classLoader &&
            service.classLoader === classLoader
        val metaPath = "$META_INF_SERVICES_PREFIX${service.name}"
        val hasSplits = isAppLoader &&
            !ProcessContext.liveApplicationInfo(app)?.splitSourceDirs.isNullOrEmpty()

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
                if (!isAppLoader) {
                    emptyList()
                } else {
                    assetContext.assets?.list(SPLIT_SERVICES_DIR)?.sorted().orEmpty()
                }
            },
            openSplitStream = { module, serviceName ->
                if (!isAppLoader) {
                    null
                } else {
                    try {
                        assetContext.assets?.open("$SPLIT_SERVICES_DIR/$module/$serviceName")
                    } catch (_: FileNotFoundException) {
                        null
                    }
                }
            },
        )
    }

    internal fun <Service : Any> loadFromSources(
        service: Class<Service>,
        classLoader: ClassLoader,
        metaInfStreams: () -> List<InputStream>,
        splitModules: () -> List<String>,
        openSplitStream: (module: String, serviceName: String) -> InputStream?,
    ): List<Service> {
        val providerNames = LinkedHashSet<String>()
        for (stream in metaInfStreams()) {
            readProviderNames(stream, providerNames)
        }
        for (module in splitModules().sorted()) {
            val stream = openSplitStream(module, service.name) ?: continue
            readProviderNames(stream, providerNames)
        }

        // Resolve all providers before running constructors so a broken entry fails cleanly
        // without partially executing earlier constructors.
        val constructors = providerNames.map { name ->
            try {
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

    private fun openMetaInfStreams(
        assetContext: Context,
        metaPath: String,
        classLoader: ClassLoader,
        useOpenNonAsset: Boolean,
    ): List<InputStream> {
        if (useOpenNonAsset) {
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
        while (urls.hasMoreElements()) {
            streams.add(urls.nextElement().openStream())
        }
        return streams
    }

    private fun readProviderNames(stream: InputStream, into: MutableSet<String>) {
        stream.bufferedReader(Charsets.UTF_8).useLines { lines ->
            lines.map { it.substringBefore('#').trim { ch -> ch <= ' ' } }
                .filter { it.isNotEmpty() }
                .forEach(into::add)
        }
    }
}

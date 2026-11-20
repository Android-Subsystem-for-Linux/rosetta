package com.github.rosetta.workers

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.AssetManager
import android.util.Log
import java.io.IOException
import java.io.InputStream
import java.lang.reflect.InvocationTargetException
import java.lang.reflect.Modifier
import java.util.ServiceConfigurationError
import java.util.ServiceLoader

/** Loads Java SPI providers from the installed APK or the requested class loader's resources. */
object ApkServiceLoader {
    private const val TAG = "ApkServiceLoader"

    fun <Service : Any> load(
        context: Context,
        service: Class<Service>,
        classLoader: ClassLoader? = service.classLoader,
    ): List<Service> {
        // AssetManager opens one matching entry. Other class paths can contribute several.
        if (classLoader !== context.classLoader || service.classLoader !== classLoader ||
            !context.applicationInfo.splitSourceDirs.isNullOrEmpty()
        ) {
            return ServiceLoader.load(service, classLoader).toList()
        }

        val path = "META-INF/services/${service.name}"
        val constructors = try {
            openNonAsset(context.assets, path).bufferedReader().useLines { lines ->
                lines.map { it.substringBefore('#').trim { character -> character <= ' ' } }
                    .filter { it.isNotEmpty() }
                    .distinct()
                    .map { name ->
                        val provider = Class.forName(name, false, classLoader).asSubclass(service)
                        if (!Modifier.isPublic(provider.modifiers)) {
                            throw IllegalAccessException("SPI provider $name is not public")
                        }
                        provider.getConstructor()
                    }.toList()
            }
        } catch (error: Exception) {
            val cause = when (error) {
                is InvocationTargetException ->
                    error.targetException as? Exception
                        ?: throw error.targetException

                is ReflectiveOperationException, is IOException, is SecurityException,
                is ClassCastException,
                -> error

                else -> throw error
            }
            Log.d(TAG, "openNonAsset failed for $path. Using ServiceLoader.", cause)
            return ServiceLoader.load(service, classLoader).toList()
        }

        // Resolve all providers before running constructors so fallback cannot replay them.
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

    // Android can hide this streaming API at runtime. Discovery then uses ServiceLoader.
    @SuppressLint("PrivateApi", "DiscouragedPrivateApi")
    private fun openNonAsset(assets: AssetManager, path: String): InputStream =
        AssetManager::class.java.getMethod("openNonAsset", String::class.java)
            .invoke(assets, path) as InputStream
}

package com.github.asl.sys.inference

import android.content.Context
import android.util.Log
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.split.ApkServiceLoader
import com.github.asl.process.ManagedSessionRole
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import com.github.asl.sys.inference.bindings.ExternalBackendSpec
import com.github.asl.sys.inference.bindings.NativeInferenceServer
import com.github.asl.sys.inference.bindings.openInferenceServer
import dalvik.system.BaseDexClassLoader
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Owns the native `libasl.inference.so` server instance, discovers installed vendor SPI backends
 * via [ApkServiceLoader], and re-binds any active container socket directories on startup.
 */
internal class InferenceSession private constructor(
    private val context: Context,
    private val native: NativeInferenceServer,
) : ManagedSessionRole.Session {
    private val closed = AtomicBoolean(false)

    override val isIdle: Boolean get() = closed.get() || native.isIdle()

    suspend fun bindContainer(containerId: String) {
        val key = InferencePaths.containerKey(containerId)
        withContext(Dispatchers.IO) {
            bindKey(key)
        }
    }

    suspend fun unbindContainer(containerId: String) {
        val key = InferencePaths.containerKey(containerId)
        withContext(Dispatchers.IO) {
            native.unbindContainer(key)
        }
    }

    fun caps(): String {
        val info = native.capabilities()
        return info.backends.joinToString(",")
    }

    fun trim() {
        if (closed.get()) return
        native.trim()
    }

    override suspend fun close() {
        if (!closed.compareAndSet(false, true)) return
        withContext(Dispatchers.IO) {
            native.shutdown()
            native.close()
        }
    }

    private fun bindKey(containerKey: String) {
        val dataDir = context.dataDir
        val grpcSock = InferencePaths.grpcSocketFileForKey(dataDir, containerKey)
        val dbusSock = InferencePaths.dbusSocketFileForKey(dataDir, containerKey)
        val modelsDir = InferencePaths.modelsDirectoryForKey(dataDir, containerKey)
        val stagingDir = InferencePaths.stagingRoot(context.codeCacheDir)
        native.bindContainer(
            containerKey = containerKey,
            grpcSocketPath = grpcSock.absolutePath,
            dbusSocketPath = dbusSock.absolutePath,
            modelsDir = modelsDir.absolutePath,
            stagingDir = stagingDir.absolutePath,
        )
    }

    companion object {
        private const val TAG = "AslInference"

        suspend fun open(context: Context): InferenceSession = withContext(Dispatchers.IO) {
            System.loadLibrary("onnxruntime")
            val ortPath = (InferenceSession::class.java.classLoader as? BaseDexClassLoader)
                ?.findLibrary("onnxruntime")
                ?: "libonnxruntime.so"

            val externalSpecs = discoverExternalBackends()
            val stagingRoot = InferencePaths.stagingRoot(context.codeCacheDir)
            if (stagingRoot.exists()) {
                stagingRoot.deleteRecursively()
            }
            val server = openInferenceServer(ortPath, externalSpecs)
            val session = InferenceSession(context, server)
            for (activeKey in InferencePaths.scanActiveContainerKeys(context.dataDir)) {
                runCatching { session.bindKey(activeKey) }.onFailure { err ->
                    Log.w(TAG, "Failed to re-bind surviving container key $activeKey", err)
                }
            }
            session
        }

        private fun discoverExternalBackends(): List<ExternalBackendSpec> {
            val freshContext = ProcessContext.freshPackageContext()
            val providers = runCatching {
                ApkServiceLoader.load(InferenceBackendProvider::class.java)
            }.onFailure { err ->
                Log.w(TAG, "Failed to discover InferenceBackendProvider SPIs", err)
            }.getOrDefault(emptyList())

            val comparator = compareByDescending<InferenceBackendProvider> { it.priority }
                .thenBy { it.id }
            return providers
                .sortedWith(comparator)
                .mapNotNull { provider ->
                    val prepared = runCatching { provider.prepare(freshContext) }
                        .onFailure { err ->
                            Log.w(TAG, "Inference backend ${provider.id} prepare failed", err)
                        }
                        .getOrNull()
                        ?: return@mapNotNull null
                    ExternalBackendSpec(
                        id = prepared.id,
                        epName = prepared.epName,
                        libraryPath = prepared.libraryPath,
                        priority = prepared.priority,
                        options = prepared.options,
                        epContextCacheDir = prepared.epContextCacheDir,
                    )
                }
        }
    }
}

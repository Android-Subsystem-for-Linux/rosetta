package com.github.asl.sys.inference

import android.content.Context
import android.util.Log
import com.bytedance.android.bytehook.ByteHook
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.split.ApkServiceLoader
import com.github.asl.process.ManagedSessionService
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import com.github.asl.sys.inference.backend.VirtualTarZstDir
import com.github.asl.sys.inference.bindings.ExternalBackendSpec
import com.github.asl.sys.inference.bindings.NativeInferenceServer
import com.github.asl.sys.inference.bindings.VirtualDirEntrySpec
import com.github.asl.sys.inference.bindings.mountVirtualTarZstDir
import com.github.asl.sys.inference.bindings.openInferenceServer
import com.github.asl.sys.inference.bindings.unmountVirtualDir
import dalvik.system.BaseDexClassLoader
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Owns the native `libasl.inference.so` server instance, discovers installed vendor SPI backends
 * via [ApkServiceLoader], mounts any zero-disk virtual `.tar.zst` directories, and re-binds active
 * container socket directories on startup.
 */
internal class InferenceSession private constructor(
    private val context: Context,
    private val native: NativeInferenceServer,
) : ManagedSessionService.Session {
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

            val (externalSpecs, mountedIds) = discoverExternalBackends()
            val stagingRoot = InferencePaths.stagingRoot(context.codeCacheDir)
            if (stagingRoot.exists()) {
                stagingRoot.deleteRecursively()
            }
            val server = try {
                openInferenceServer(ortPath, externalSpecs)
            } catch (err: Throwable) {
                rollbackVirtualDirs(mountedIds)
                throw err
            }
            val session = InferenceSession(context, server)
            for (activeKey in InferencePaths.scanActiveContainerKeys(context.dataDir)) {
                runCatching { session.bindKey(activeKey) }.onFailure { err ->
                    Log.w(TAG, "Failed to re-bind surviving container key $activeKey", err)
                }
            }
            session
        }

        private fun discoverExternalBackends(): Pair<List<ExternalBackendSpec>, List<ULong>> {
            val freshContext = ProcessContext.freshPackageContext()
            val providers = runCatching {
                ApkServiceLoader.load(InferenceBackendProvider::class.java)
            }.onFailure { err ->
                Log.w(TAG, "Failed to discover InferenceBackendProvider SPIs", err)
            }.getOrDefault(emptyList())

            val comparator = compareByDescending<InferenceBackendProvider> { it.priority }
                .thenBy { it.id }
            val specs = mutableListOf<ExternalBackendSpec>()
            val allMountedIds = mutableListOf<ULong>()

            for (provider in providers.sortedWith(comparator)) {
                val prepared = runCatching { provider.prepare(freshContext) }
                    .onFailure { err ->
                        Log.w(TAG, "Inference backend ${provider.id} prepare failed", err)
                    }
                    .getOrNull()
                    ?: continue

                val backendMountedIds = mutableListOf<ULong>()
                val activated = runCatching {
                    mountVirtualDirs(prepared.virtualDirs, backendMountedIds)
                    preloadLibraries(prepared.preloadLibraryPaths)
                }.onFailure { err ->
                    rollbackVirtualDirs(backendMountedIds)
                    Log.w(
                        TAG,
                        "Inference backend ${prepared.id} activation failed; skipping backend",
                        err,
                    )
                }
                if (activated.isFailure) {
                    continue
                }

                allMountedIds.addAll(backendMountedIds)
                specs.add(
                    ExternalBackendSpec(
                        id = prepared.id,
                        epName = prepared.epName,
                        libraryPath = prepared.libraryPath,
                        priority = prepared.priority,
                        options = prepared.options,
                        epContextCacheDir = prepared.epContextCacheDir,
                    ),
                )
            }
            return specs to allMountedIds
        }

        private fun mountVirtualDirs(
            virtualDirs: List<VirtualTarZstDir>,
            mountedIds: MutableList<ULong>,
        ) {
            if (virtualDirs.isEmpty()) return
            var detachedCount = 0
            try {
                val initCode = ByteHook.init()
                check(initCode == 0) { "ByteHook.init() failed with code $initCode" }
                for (dir in virtualDirs) {
                    require(dir.archiveOffset >= 0L) {
                        "Negative archiveOffset ${dir.archiveOffset} for ${dir.mountPrefix}"
                    }
                    require(dir.archiveLength > 0L) {
                        "Non-positive archiveLength ${dir.archiveLength} for ${dir.mountPrefix}"
                    }
                    require(dir.zstdWindowLogMax > 0) {
                        "Non-positive zstdWindowLogMax ${dir.zstdWindowLogMax} for ${dir.mountPrefix}"
                    }
                    val entries = dir.entries.map { entry ->
                        require(entry.uncompressedSize >= 0L) {
                            "Negative uncompressedSize ${entry.uncompressedSize} for ${entry.name}"
                        }
                        VirtualDirEntrySpec(
                            name = entry.name,
                            uncompressedSize = entry.uncompressedSize.toULong(),
                        )
                    }
                    val rawFd = dir.archiveFd.detachFd()
                    detachedCount++
                    val mountId = mountVirtualTarZstDir(
                        mountPrefix = dir.mountPrefix,
                        archiveFd = rawFd,
                        archiveOffset = dir.archiveOffset.toULong(),
                        archiveLength = dir.archiveLength.toULong(),
                        zstdWindowLogMax = dir.zstdWindowLogMax.toUInt(),
                        callerLibPrefixes = dir.callerLibPrefixes,
                        entries = entries,
                    )
                    mountedIds.add(mountId)
                }
            } finally {
                for (index in detachedCount until virtualDirs.size) {
                    runCatching { virtualDirs[index].archiveFd.close() }.onFailure {}
                }
            }
        }

        // Paths come strictly from signed Split APK BaseDexClassLoader.findLibrary(), never writable storage.
        @Suppress("UnsafeDynamicallyLoadedCode")
        private fun preloadLibraries(paths: List<String>) {
            for (path in paths) {
                System.load(path)
            }
        }

        private fun rollbackVirtualDirs(mountedIds: List<ULong>) {
            for (mountId in mountedIds) {
                runCatching { unmountVirtualDir(mountId) }.onFailure {}
            }
        }
    }
}

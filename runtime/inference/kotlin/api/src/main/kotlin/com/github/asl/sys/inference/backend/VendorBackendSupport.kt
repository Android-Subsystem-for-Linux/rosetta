package com.github.asl.sys.inference.backend

import android.content.Context
import android.util.Log
import androidx.core.util.AtomicFile
import com.github.asl.foundation.os.DeviceSocInfo
import dalvik.system.BaseDexClassLoader
import java.io.File

/**
 * Reusable runtime helpers for optional vendor inference Split APKs (Qualcomm QNN, MediaTek
 * NeuroPilot, etc.): split-local library resolution, public vendor library probing, versioned
 * non-backed-up asset & EPContext cache directory management, and atomic ready-marker checks.
 */
object VendorBackendSupport {
    private const val READY_MARKER = ".ready"

    /**
     * Resolves the absolute path of native library [libBaseName] (without `lib` prefix / `.so`
     * suffix) from [anchorClass]'s Split APK classloader.
     */
    fun findNativeLibrary(anchorClass: Class<*>, libBaseName: String): String? =
        (anchorClass.classLoader as? BaseDexClassLoader)?.findLibrary(libBaseName)

    /**
     * Probes whether an Android public vendor library (declared via `<uses-native-library
     * android:required="false"/>`, e.g. `"cdsprpc"` or `"neuronusdk_adapter.mtk"`) is loadable in
     * this process's linker namespace.
     */
    fun tryLoadSystemLibrary(libBaseName: String, tag: String): Boolean = try {
        System.loadLibrary(libBaseName)
        true
    } catch (err: UnsatisfiedLinkError) {
        if (Log.isLoggable(tag, Log.INFO)) {
            Log.i(tag, "System vendor library lib$libBaseName.so unavailable: ${err.message}")
        }
        false
    }

    /**
     * Preloads an ordered list of split-bundled native libraries resolved from [anchorClass]'s
     * Split APK classloader, returning `false` on the first failure without throwing.
     */
    // Path comes strictly from the signed APK's BaseDexClassLoader.findLibrary(), never writable storage.
    @Suppress("UnsafeDynamicallyLoadedCode")
    fun preloadLibraries(anchorClass: Class<*>, libBaseNames: List<String>, tag: String): Boolean {
        for (name in libBaseNames) {
            val resolved = findNativeLibrary(anchorClass, name)
            if (resolved == null) {
                Log.w(tag, "Split native library lib$name.so not found in classloader")
                return false
            }
            try {
                System.load(resolved)
            } catch (err: UnsatisfiedLinkError) {
                Log.w(tag, "Failed to preload $resolved: ${err.message}")
                return false
            }
        }
        return true
    }

    /**
     * Ensures `<noBackupFilesDir>/inference/<vendorId>/<sdkVersion>/` exists and removes any older
     * sibling version directories. Uses [Context.getNoBackupFilesDir] so regenerated APK payloads
     * never consume Android Auto Backup quota or device migration bandwidth.
     */
    fun runtimeAssetsDir(context: Context, vendorId: String, sdkVersion: String): File {
        val vendorRoot = File(
            File(context.noBackupFilesDir, "inference"),
            DeviceSocInfo.sanitizeSegment(vendorId),
        )
        val versionSegment = DeviceSocInfo.sanitizeSegment(sdkVersion)
        pruneStaleSiblings(vendorRoot, keepName = versionSegment)
        return File(vendorRoot, versionSegment).apply { mkdirs() }
    }

    /**
     * Ensures `<codeCacheDir>/inference/ep_context/<vendorId>/<sdkVersion>/<socModel>/` exists,
     * prunes stale sibling SDK versions, and sweeps orphaned `.tmp.*.ctx.onnx` files from prior
     * interrupted compilations.
     */
    fun epContextCacheDir(
        context: Context,
        vendorId: String,
        sdkVersion: String,
        socModel: String = DeviceSocInfo.socModel(),
    ): File {
        val vendorRoot = File(
            File(context.codeCacheDir, "inference/ep_context"),
            DeviceSocInfo.sanitizeSegment(vendorId),
        )
        val versionSegment = DeviceSocInfo.sanitizeSegment(sdkVersion)
        pruneStaleSiblings(vendorRoot, keepName = versionSegment)
        val socSegment = DeviceSocInfo.sanitizeSegment(socModel)
        return File(File(vendorRoot, versionSegment), socSegment).apply {
            mkdirs()
            sweepOrphanTempFiles(this)
        }
    }

    /** Returns `true` iff [dir] contains a `.ready` marker matching [fingerprint]. */
    fun isReady(dir: File, fingerprint: String): Boolean {
        val marker = File(dir, READY_MARKER)
        return runCatching {
            AtomicFile(marker).readFully().decodeToString().trim() == fingerprint
        }.getOrDefault(false)
    }

    /** Atomically records [fingerprint] in [dir]`.ready` via [AtomicFile]. */
    fun markReady(dir: File, fingerprint: String) {
        val atomic = AtomicFile(File(dir, READY_MARKER))
        val stream = atomic.startWrite()
        try {
            stream.write(fingerprint.encodeToByteArray())
            atomic.finishWrite(stream)
        } catch (err: Throwable) {
            atomic.failWrite(stream)
            throw err
        }
    }

    internal fun pruneStaleSiblings(parentDir: File, keepName: String) {
        val children = parentDir.listFiles() ?: return
        for (child in children) {
            if (child.name != keepName) {
                child.deleteRecursively()
            }
        }
    }

    internal fun sweepOrphanTempFiles(dir: File) {
        val children = dir.listFiles() ?: return
        for (child in children) {
            if (child.isFile && child.name.startsWith(".") && child.name.endsWith(".ctx.onnx")) {
                child.delete()
            }
        }
    }
}

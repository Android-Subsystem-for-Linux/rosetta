package com.github.asl.sys.inference.qnn

import android.content.Context
import android.content.res.AssetFileDescriptor
import android.os.ParcelFileDescriptor
import android.system.Os
import android.util.Log
import com.github.asl.foundation.os.DeviceSocInfo
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import com.github.asl.sys.inference.backend.PreparedBackend
import com.github.asl.sys.inference.backend.VendorBackendSupport
import com.github.asl.sys.inference.backend.VirtualDirEntry
import com.github.asl.sys.inference.backend.VirtualTarZstDir
import com.google.auto.service.AutoService

/**
 * Qualcomm QNN HTP inference backend SPI implementation shipped inside optional
 * `split_inference_qnn` (excluded from the monolithic APK).
 *
 * Locates host ARM64 QNN libraries in `split_inference_qnn`'s `lib/arm64-v8a/`, opens the
 * `ZIP_STORED` `inference/qnn/skel.tar.zst` asset descriptor for zero-disk virtual directory
 * mounting (served to `libcdsprpc.so` via ByteHook PLT hooks + on-demand sealed `memfd`), and
 * configures `ADSP_LIBRARY_PATH` so `libQnnHtp.so` performs HTP probing and Stub/Skel selection
 * directly via FastRPC.
 */
@AutoService(InferenceBackendProvider::class)
class QnnBackendProvider : InferenceBackendProvider {
    override val id: String = BACKEND_ID
    override val priority: Int = BACKEND_PRIORITY

    override fun prepare(context: Context): PreparedBackend? {
        if (!VendorBackendSupport.tryLoadSystemLibrary(CDSPRPC_LIB, TAG)) {
            return null
        }

        val providerPath = VendorBackendSupport.findNativeLibrary(
            QnnBackendProvider::class.java,
            ORT_QNN_PROVIDER_LIB,
        )
        val preloadPaths = PRELOAD_LIBS.map { name ->
            VendorBackendSupport.findNativeLibrary(QnnBackendProvider::class.java, name)
        }
        if (providerPath == null || preloadPaths.any { it == null }) {
            Log.w(TAG, "QNN native libraries missing in split classloader")
            return null
        }
        val resolvedPreloadPaths = preloadPaths.filterNotNull()
        val htpPath = resolvedPreloadPaths.last()

        val socModel = DeviceSocInfo.socModel()
        val cacheDir = VendorBackendSupport.epContextCacheDir(
            context = context,
            vendorId = BACKEND_ID,
            sdkVersion = SDK_VERSION,
            socModel = socModel,
        )

        val virtualDir = openSkelVirtualDir(context) ?: return null
        try {
            Os.setenv(
                ADSP_LIBRARY_PATH_ENV,
                buildAdspLibraryPath(SKEL_VIRTUAL_DIR, Os.getenv(ADSP_LIBRARY_PATH_ENV)),
                true,
            )
        } catch (err: Throwable) {
            runCatching { virtualDir.archiveFd.close() }.onFailure {}
            throw err
        }

        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "Prepared QNN HTP backend (soc=$socModel, skelVirtualDir=$SKEL_VIRTUAL_DIR, " +
                    "skelCount=${virtualDir.entries.size}, epContextCache=${cacheDir.absolutePath})",
            )
        }
        return PreparedBackend(
            id = BACKEND_ID,
            epName = ORT_EP_NAME,
            libraryPath = providerPath,
            priority = BACKEND_PRIORITY,
            options = mapOf(
                "backend_path" to htpPath,
                "htp_performance_mode" to "burst",
                "htp_graph_finalization_optimization_mode" to "2",
                "enable_htp_fp16_precision" to "1",
            ),
            epContextCacheDir = cacheDir.absolutePath,
            virtualDirs = listOf(virtualDir),
            preloadLibraryPaths = resolvedPreloadPaths,
        )
    }

    private fun openSkelVirtualDir(context: Context): VirtualTarZstDir? {
        val entries = QnnSkelManifest.SIZES.entries.map { (name, size) ->
            VirtualDirEntry(name = name, uncompressedSize = size)
        }
        if (entries.isEmpty()) {
            Log.w(TAG, "QnnSkelManifest contains no entries")
            return null
        }
        return ProcessContext.openAssetFd(SKEL_ASSET_PATH, context).use { afd ->
            val startOffset = afd.startOffset
            val length = validateAssetSliceLength(
                startOffset = startOffset,
                declaredLength = afd.declaredLength,
                totalLength = afd.length,
            ) ?: run {
                Log.w(
                    TAG,
                    "Invalid QNN skel asset slice (offset=$startOffset, " +
                        "declaredLength=${afd.declaredLength}, length=${afd.length})",
                )
                return null
            }
            val dupFd = ParcelFileDescriptor.dup(afd.fileDescriptor)
            VirtualTarZstDir(
                mountPrefix = SKEL_VIRTUAL_DIR,
                archiveFd = dupFd,
                archiveOffset = startOffset,
                archiveLength = length,
                zstdWindowLogMax = SKEL_MAX_WINDOW_LOG,
                callerLibPrefixes = SKEL_CALLER_LIB_PREFIXES,
                entries = entries,
            )
        }
    }

    internal companion object {
        private const val TAG = "AslInferenceQnn"
        private const val BACKEND_ID = "qnn"
        private const val SDK_VERSION = "2.53.0"
        private const val BACKEND_PRIORITY = 100
        private const val ORT_EP_NAME = "QNNExecutionProvider"
        private const val CDSPRPC_LIB = "cdsprpc"
        private const val ORT_QNN_PROVIDER_LIB = "onnxruntime_providers_qnn"
        private const val ADSP_LIBRARY_PATH_ENV = "ADSP_LIBRARY_PATH"
        private const val SKEL_ASSET_PATH = "inference/qnn/skel.tar.zst"
        private const val SKEL_MAX_WINDOW_LOG = 25
        internal const val SKEL_VIRTUAL_DIR = "/__asl_qnn_skel__"
        private val PRELOAD_LIBS = listOf("QnnSystem", "QnnHtpPrepare", "QnnHtp")
        private val SKEL_CALLER_LIB_PREFIXES = listOf("libcdsprpc.so", "libfastrpc", "libQnn")
        private val DEFAULT_VENDOR_ADSP_DIRS = listOf(
            "/vendor/lib/rfsa/adsp",
            "/vendor/dsp/cdsp",
            "/system/lib/rfsa/adsp",
        )

        /**
         * Validates an [AssetFileDescriptor] slice, rejecting unknown declared lengths when paired
         * with a non-zero offset (where `afd.length` would span the remainder of the container APK)
         * as well as non-positive lengths or negative offsets.
         */
        internal fun validateAssetSliceLength(
            startOffset: Long,
            declaredLength: Long,
            totalLength: Long,
        ): Long? {
            if (startOffset < 0L) return null
            if (startOffset > 0L && declaredLength == AssetFileDescriptor.UNKNOWN_LENGTH) {
                return null
            }
            return totalLength.takeIf { it > 0L }
        }

        /**
         * Prepends [skelDir] to `ADSP_LIBRARY_PATH` while preserving existing entries and standard
         * Qualcomm vendor DSP search paths without duplicates.
         */
        internal fun buildAdspLibraryPath(skelDir: String, existing: String?): String {
            val ordered = linkedSetOf<String>()
            ordered.add(skelDir)
            existing
                .orEmpty()
                .split(';')
                .map { it.trim() }
                .filter { it.isNotEmpty() }
                .forEach { ordered.add(it) }
            DEFAULT_VENDOR_ADSP_DIRS.forEach { ordered.add(it) }
            return ordered.joinToString(";")
        }
    }
}

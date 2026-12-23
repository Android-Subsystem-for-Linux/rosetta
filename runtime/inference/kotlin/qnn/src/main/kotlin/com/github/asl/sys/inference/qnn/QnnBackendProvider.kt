package com.github.asl.sys.inference.qnn

import android.content.Context
import android.system.Os
import android.util.Log
import com.github.asl.foundation.io.ZstdTarExtractor
import com.github.asl.foundation.os.DeviceSocInfo
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import com.github.asl.sys.inference.backend.PreparedBackend
import com.github.asl.sys.inference.backend.VendorBackendSupport
import com.google.auto.service.AutoService
import java.io.File

/**
 * Qualcomm QNN HTP inference backend SPI implementation shipped inside optional
 * `split_inference_qnn` (excluded from the GPL-3.0 monolithic APK).
 *
 * Extracts all 7 Hexagon HTP Skels (v68–v85) from the solid `skel.tar.zst` archive into
 * `<noBackupFilesDir>/inference/qnn/<sdkVersion>/`, sets `ADSP_LIBRARY_PATH`, and delegates HTP
 * hardware probing and Stub/Skel selection directly to `libQnnHtp.so` via FastRPC.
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
        val htpPath = VendorBackendSupport.findNativeLibrary(
            QnnBackendProvider::class.java,
            QNN_HTP_LIB,
        )
        if (providerPath == null || htpPath == null) {
            Log.w(TAG, "QNN native libraries missing in split classloader")
            return null
        }

        val skelDir = ensureSkelsExtracted(context) ?: return null
        val adspPath = buildAdspLibraryPath(
            skelDir = skelDir.absolutePath,
            existing = Os.getenv(ADSP_LIBRARY_PATH_ENV),
        )
        Os.setenv(ADSP_LIBRARY_PATH_ENV, adspPath, true)

        if (!VendorBackendSupport.preloadLibraries(
                anchorClass = QnnBackendProvider::class.java,
                libBaseNames = PRELOAD_LIBS,
                tag = TAG,
            )
        ) {
            return null
        }

        val socModel = DeviceSocInfo.socModel()
        val cacheDir = VendorBackendSupport.epContextCacheDir(
            context = context,
            vendorId = BACKEND_ID,
            sdkVersion = QNN_SDK_VERSION,
            socModel = socModel,
        )
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "Prepared QNN HTP backend (soc=$socModel, skelDir=${skelDir.absolutePath}, " +
                    "epContextCache=${cacheDir.absolutePath})",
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
        )
    }

    private fun ensureSkelsExtracted(context: Context): File? {
        val skelDir = VendorBackendSupport.runtimeAssetsDir(
            context = context,
            vendorId = BACKEND_ID,
            sdkVersion = QNN_SDK_VERSION,
        )
        if (VendorBackendSupport.isReady(skelDir, QNN_SDK_VERSION) &&
            ALL_SKELS.all { File(skelDir, it).isFile }
        ) {
            return skelDir
        }
        val extracted = runCatching {
            ZstdTarExtractor.extractAsset(
                assets = context.assets,
                assetPath = SKEL_ASSET_PATH,
                destDir = skelDir,
                allowedNames = emptySet(),
                maxWindowLog = SKEL_WINDOW_LOG,
            )
        }.onFailure { err ->
            Log.w(TAG, "Failed to extract $SKEL_ASSET_PATH into ${skelDir.absolutePath}", err)
        }.getOrNull() ?: return null

        if (!ALL_SKELS.all { File(skelDir, it).isFile }) {
            Log.w(TAG, "Incomplete QNN Skel extraction from $SKEL_ASSET_PATH: $extracted")
            return null
        }
        VendorBackendSupport.markReady(skelDir, QNN_SDK_VERSION)
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(TAG, "Extracted ${extracted.size} QNN Skel(s) into ${skelDir.absolutePath}")
        }
        return skelDir
    }

    internal companion object {
        const val TAG = "AslInferenceQnn"
        const val BACKEND_ID = "qnn"
        const val BACKEND_PRIORITY = 100
        const val ORT_EP_NAME = "QNNExecutionProvider"
        const val QNN_SDK_VERSION = "2.53.0"
        const val CDSPRPC_LIB = "cdsprpc"
        const val ORT_QNN_PROVIDER_LIB = "onnxruntime_providers_qnn"
        const val QNN_HTP_LIB = "QnnHtp"
        const val SKEL_ASSET_PATH = "inference/qnn/skel.tar.zst"
        const val SKEL_WINDOW_LOG = 25
        const val ADSP_LIBRARY_PATH_ENV = "ADSP_LIBRARY_PATH"
        val PRELOAD_LIBS = listOf("QnnSystem", "QnnHtpPrepare", "QnnHtp")
        val ALL_SKELS: List<String> = listOf(
            "libQnnHtpV68Skel.so",
            "libQnnHtpV69Skel.so",
            "libQnnHtpV73Skel.so",
            "libQnnHtpV75Skel.so",
            "libQnnHtpV79Skel.so",
            "libQnnHtpV81Skel.so",
            "libQnnHtpV85Skel.so",
        )
        private val DEFAULT_VENDOR_ADSP_DIRS = listOf(
            "/vendor/lib/rfsa/adsp",
            "/vendor/dsp/cdsp",
            "/system/lib/rfsa/adsp",
        )

        /**
         * Prepends [skelDir] to `ADSP_LIBRARY_PATH` while preserving existing entries and standard
         * Qualcomm vendor DSP search paths without duplicates.
         */
        fun buildAdspLibraryPath(skelDir: String, existing: String?): String {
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

package com.github.asl.sys.inference.qnn

import android.content.Context
import android.system.Os
import android.util.Log
import com.github.asl.foundation.io.ZstdBundles
import com.github.asl.foundation.os.DeviceSocInfo
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import com.github.asl.sys.inference.backend.PreparedBackend
import com.github.asl.sys.inference.backend.VendorBackendSupport
import com.google.auto.service.AutoService

/**
 * Qualcomm QNN HTP inference backend SPI implementation shipped inside optional
 * `split_inference_qnn` (excluded from the monolithic APK).
 *
 * Loads host ARM64 QNN libraries directly from `split_inference_qnn`'s `lib/arm64-v8a/`, consumes
 * the pre-extracted [QnnZstdBundle] Hexagon Skel directory for `ADSP_LIBRARY_PATH`, and delegates
 * HTP hardware probing and Stub/Skel selection directly to `libQnnHtp.so` via FastRPC.
 */
@AutoService(InferenceBackendProvider::class)
class QnnBackendProvider : InferenceBackendProvider {
    override val id: String = QnnZstdBundle.ID
    override val priority: Int = BACKEND_PRIORITY

    override fun prepare(context: Context): PreparedBackend? {
        if (!VendorBackendSupport.tryLoadSystemLibrary(QnnZstdBundle.CDSPRPC_LIB, TAG)) {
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

        val skelDir = ZstdBundles.readyDir(QnnZstdBundle.ID) ?: run {
            Log.w(TAG, "QNN Skel ZstdBundle '${QnnZstdBundle.ID}' is not ready on disk")
            return null
        }

        val skelPath = skelDir.absolutePath
        Os.setenv(
            ADSP_LIBRARY_PATH_ENV,
            buildAdspLibraryPath(skelPath, Os.getenv(ADSP_LIBRARY_PATH_ENV)),
            true,
        )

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
            vendorId = QnnZstdBundle.ID,
            sdkVersion = QnnZstdBundle.VERSION,
            socModel = socModel,
        )
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "Prepared QNN HTP backend (soc=$socModel, skelDir=$skelPath, " +
                    "epContextCache=${cacheDir.absolutePath})",
            )
        }
        return PreparedBackend(
            id = QnnZstdBundle.ID,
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

    internal companion object {
        const val TAG = QnnZstdBundle.TAG
        const val BACKEND_PRIORITY = 100
        const val ORT_EP_NAME = "QNNExecutionProvider"
        const val ORT_QNN_PROVIDER_LIB = "onnxruntime_providers_qnn"
        const val QNN_HTP_LIB = "QnnHtp"
        const val ADSP_LIBRARY_PATH_ENV = "ADSP_LIBRARY_PATH"
        val PRELOAD_LIBS = listOf("QnnSystem", "QnnHtpPrepare", "QnnHtp")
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

// Licensed under GNU AGPL-3.0 with the Hardware Acceleration Runtime Linking Exception;
// see LICENSE and LICENSE-EXCEPTION in the repository root.

package com.github.asl.sys.inference.qnn

import android.content.Context
import android.system.Os
import android.util.Log
import com.github.asl.foundation.io.NativeLibraryLoader
import com.github.asl.foundation.io.ZstdBundles
import com.github.asl.foundation.os.DeviceSocInfo
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import com.github.asl.sys.inference.backend.PreparedBackend
import com.github.asl.sys.inference.backend.VendorBackendSupport
import com.google.auto.service.AutoService
import java.io.File

/**
 * Qualcomm QNN HTP inference backend SPI implementation shipped inside optional
 * `split_inference_qnn` (excluded from the monolithic APK; see `LICENSE-EXCEPTION`).
 *
 * Consumes the pre-extracted [QnnZstdBundle] directory prepared at startup, sets
 * `ADSP_LIBRARY_PATH`, loads the core QNN libraries through [NativeLibraryLoader], and delegates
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

        val bundleDir = ZstdBundles.readyDir(QnnZstdBundle.ID) ?: run {
            Log.w(TAG, "QNN ZstdBundle '${QnnZstdBundle.ID}' is not ready on disk")
            return null
        }

        val bundlePath = bundleDir.absolutePath
        Os.setenv(
            ADSP_LIBRARY_PATH_ENV,
            buildAdspLibraryPath(bundlePath, Os.getenv(ADSP_LIBRARY_PATH_ENV)),
            true,
        )

        try {
            NativeLibraryLoader.load("QnnSystem", "QnnHtpPrepare", "QnnHtp")
        } catch (err: UnsatisfiedLinkError) {
            Log.w(TAG, "Failed to load QNN core libraries from $bundlePath", err)
            return null
        }

        val providerPath = File(bundleDir, QnnZstdBundle.ORT_QNN_PROVIDER_FILE).absolutePath
        val htpPath = File(bundleDir, QnnZstdBundle.QNN_HTP_FILE).absolutePath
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
                "Prepared QNN HTP backend (soc=$socModel, bundleDir=$bundlePath, " +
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
        const val ADSP_LIBRARY_PATH_ENV = "ADSP_LIBRARY_PATH"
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

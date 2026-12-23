package com.github.asl.sys.inference.qnn

import android.content.Context
import android.system.Os
import android.util.Log
import com.github.asl.foundation.io.CompressedNativeBundle
import com.github.asl.foundation.os.DeviceSocInfo
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import com.github.asl.sys.inference.backend.PreparedBackend
import com.github.asl.sys.inference.backend.VendorBackendSupport
import com.google.auto.service.AutoService
import java.io.IOException

/**
 * Qualcomm QNN HTP inference backend SPI implementation shipped inside optional
 * `split_inference_qnn` (excluded from the GPL-3.0 monolithic APK).
 *
 * Mounts all 18 QNN runtime, ORT EP, Stub, and Hexagon Skel libraries from the solid `qnn.tar.zst`
 * archive via [CompressedNativeBundle] into `<noBackupFilesDir>/native-bundles/qnn/<version>/`,
 * sets `ADSP_LIBRARY_PATH`, preloads the core QNN libraries through `SoLoader`, and delegates HTP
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

        val mounted = try {
            CompressedNativeBundle.mount(
                assets = context.assets,
                bundleId = BACKEND_ID,
                version = BUNDLE_VERSION,
                assetPath = BUNDLE_ASSET_PATH,
                requiredFiles = ALL_BUNDLE_FILES,
                maxWindowLog = BUNDLE_WINDOW_LOG,
            )
        } catch (err: IOException) {
            Log.w(TAG, "Failed to mount QNN native bundle $BUNDLE_ASSET_PATH", err)
            return null
        }

        val bundleDir = mounted.directory.absolutePath
        val adspPath = buildAdspLibraryPath(
            skelDir = bundleDir,
            existing = Os.getenv(ADSP_LIBRARY_PATH_ENV),
        )
        Os.setenv(ADSP_LIBRARY_PATH_ENV, adspPath, true)

        try {
            mounted.loadLibraries(PRELOAD_LIBS)
        } catch (err: UnsatisfiedLinkError) {
            Log.w(TAG, "Failed to preload QNN core libraries from $bundleDir", err)
            return null
        }

        val providerPath: String
        val htpPath: String
        try {
            providerPath = mounted.file(ORT_QNN_PROVIDER_FILE).absolutePath
            htpPath = mounted.file(QNN_HTP_FILE).absolutePath
        } catch (err: IOException) {
            Log.w(TAG, "QNN bundle missing entry library in $bundleDir", err)
            return null
        }

        val socModel = DeviceSocInfo.socModel()
        val cacheDir = VendorBackendSupport.epContextCacheDir(
            context = context,
            vendorId = BACKEND_ID,
            sdkVersion = BUNDLE_VERSION,
            socModel = socModel,
        )
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "Prepared QNN HTP backend (soc=$socModel, bundleDir=$bundleDir, " +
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

    internal companion object {
        const val TAG = "AslInferenceQnn"
        const val BACKEND_ID = "qnn"
        const val BACKEND_PRIORITY = 100
        const val ORT_EP_NAME = "QNNExecutionProvider"
        const val BUNDLE_VERSION = "2.53.0-ort2.9.0"
        const val CDSPRPC_LIB = "cdsprpc"
        const val ORT_QNN_PROVIDER_FILE = "libonnxruntime_providers_qnn.so"
        const val QNN_HTP_FILE = "libQnnHtp.so"
        const val BUNDLE_ASSET_PATH = "inference/qnn/qnn.tar.zst"
        const val BUNDLE_WINDOW_LOG = 25
        const val ADSP_LIBRARY_PATH_ENV = "ADSP_LIBRARY_PATH"
        val PRELOAD_LIBS = listOf("QnnSystem", "QnnHtpPrepare", "QnnHtp")
        val ALL_BUNDLE_FILES: List<String> = listOf(
            ORT_QNN_PROVIDER_FILE,
            QNN_HTP_FILE,
            "libQnnHtpPrepare.so",
            "libQnnSystem.so",
            "libQnnHtpV68Stub.so",
            "libQnnHtpV69Stub.so",
            "libQnnHtpV73Stub.so",
            "libQnnHtpV75Stub.so",
            "libQnnHtpV79Stub.so",
            "libQnnHtpV81Stub.so",
            "libQnnHtpV85Stub.so",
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

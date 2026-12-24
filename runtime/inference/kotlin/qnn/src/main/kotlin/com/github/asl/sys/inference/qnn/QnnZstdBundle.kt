// Licensed under GNU AGPL-3.0 with the Hardware Acceleration Runtime Linking Exception;
// see LICENSE and LICENSE-EXCEPTION in the repository root.

package com.github.asl.sys.inference.qnn

import com.github.asl.foundation.io.ZstdBundle
import com.github.asl.sys.inference.backend.VendorBackendSupport
import com.google.auto.service.AutoService

/**
 * Qualcomm QNN HTP [ZstdBundle] SPI shipped in optional `split_inference_qnn`.
 *
 * Declares the solid `qnn.tar.zst` archive containing all 18 QNN runtime, ORT EP, Stub, and
 * Hexagon Skel libraries so startup extracts them atomically as `0400` on Qualcomm devices (where
 * `libcdsprpc.so` is present) before inference roles start.
 */
@AutoService(ZstdBundle::class)
class QnnZstdBundle : ZstdBundle {
    override val id: String = ID
    override val version: String = VERSION
    override val assetPath: String = ASSET_PATH
    override val requiredFiles: Collection<String> = FILES
    override val maxWindowLog: Int = WINDOW_LOG

    override fun isApplicable(): Boolean =
        VendorBackendSupport.tryLoadSystemLibrary(CDSPRPC_LIB, TAG)

    internal companion object {
        const val TAG = "AslInferenceQnn"
        const val ID = "qnn"
        const val VERSION = "2.53.0-ort2.9.0"
        const val ASSET_PATH = "inference/qnn/qnn.tar.zst"
        const val WINDOW_LOG = 25
        const val CDSPRPC_LIB = "cdsprpc"
        const val ORT_QNN_PROVIDER_FILE = "libonnxruntime_providers_qnn.so"
        const val QNN_HTP_FILE = "libQnnHtp.so"
        private val HTP_ARCHS = listOf(68, 69, 73, 75, 79, 81, 85)
        val FILES: List<String> = listOf(
            ORT_QNN_PROVIDER_FILE,
            QNN_HTP_FILE,
            "libQnnHtpPrepare.so",
            "libQnnSystem.so",
        ) + HTP_ARCHS.flatMap { arch ->
            listOf("libQnnHtpV${arch}Stub.so", "libQnnHtpV${arch}Skel.so")
        }
    }
}

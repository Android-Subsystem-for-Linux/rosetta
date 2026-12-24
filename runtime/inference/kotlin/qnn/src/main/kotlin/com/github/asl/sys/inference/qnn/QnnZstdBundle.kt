package com.github.asl.sys.inference.qnn

import com.github.asl.foundation.io.ZstdBundle
import com.github.asl.sys.inference.backend.VendorBackendSupport
import com.google.auto.service.AutoService

/**
 * Qualcomm QNN HTP [ZstdBundle] SPI shipped in optional `split_inference_qnn`.
 *
 * Declares the solid `skel.tar.zst` archive containing the 7 Hexagon ELF32 HTP Skel binaries
 * (v68–v85) so startup extracts them atomically on Qualcomm devices (where `libcdsprpc.so` is
 * present) before inference roles start. Host ARM64 libraries stay in `lib/arm64-v8a/`.
 */
@AutoService(ZstdBundle::class)
class QnnZstdBundle : ZstdBundle {
    override val id: String = ID
    override val version: String = VERSION
    override val assetPath: String = ASSET_PATH
    override val requiredFiles: Collection<String> = SKEL_FILES
    override val maxWindowLog: Int = WINDOW_LOG

    override fun isApplicable(): Boolean =
        VendorBackendSupport.tryLoadSystemLibrary(CDSPRPC_LIB, TAG)

    internal companion object {
        const val TAG = "AslInferenceQnn"
        const val ID = "qnn"
        const val VERSION = "2.53.0"
        const val ASSET_PATH = "inference/qnn/skel.tar.zst"
        const val WINDOW_LOG = 25
        const val CDSPRPC_LIB = "cdsprpc"
        private val HTP_ARCHS = listOf(68, 69, 73, 75, 79, 81, 85)
        val SKEL_FILES: List<String> = HTP_ARCHS.map { arch -> "libQnnHtpV${arch}Skel.so" }
    }
}

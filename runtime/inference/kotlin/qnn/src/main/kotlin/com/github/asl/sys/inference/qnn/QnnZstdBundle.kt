package com.github.asl.sys.inference.qnn

import com.github.asl.foundation.io.ZstdBundle
import com.google.auto.service.AutoService

/**
 * Qualcomm QNN HTP [ZstdBundle] SPI shipped in optional `split_inference_qnn`.
 *
 * Declares the solid `skel.tar.zst` archive containing the 7 Hexagon ELF32 HTP Skel binaries
 * (v68–v85) for on-demand extraction via [com.github.asl.foundation.io.ZstdBundles.ensureReady]
 * and orphan cleanup after uninstall via [com.github.asl.foundation.io.ZstdBundles.pruneOrphans].
 * Host ARM64 libraries stay in `lib/arm64-v8a/`.
 */
@AutoService(ZstdBundle::class)
class QnnZstdBundle : ZstdBundle by Spec {
    internal object Spec : ZstdBundle {
        const val TAG = "AslInferenceQnn"
        override val id: String = "qnn"
        override val version: String = "2.53.0"
        override val assetPath: String = "inference/qnn/skel.tar.zst"
        override val maxWindowLog: Int = 25
        private val HTP_ARCHS = listOf(68, 69, 73, 75, 79, 81, 85)
        override val requiredFiles: List<String> =
            HTP_ARCHS.map { arch -> "libQnnHtpV${arch}Skel.so" }
    }
}

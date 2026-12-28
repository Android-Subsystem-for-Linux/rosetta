package com.github.asl.sys.graphics

import com.github.asl.foundation.io.ZstdBundle
import com.google.auto.service.AutoService

/**
 * Mesa Turnip (Adreno 6xx/7xx/8xx) [ZstdBundle] SPI shipped in optional `split_graphics`.
 *
 * Declares `turnip.tar.zst` containing `vulkan.ad07xx.so` and `vulkan.ad08xx.so` for on-demand
 * atomic extraction via [com.github.asl.foundation.io.ZstdBundles.ensureReady] and orphan cleanup
 * via [com.github.asl.foundation.io.ZstdBundles.pruneOrphans]. Both libraries require Android API
 * 30+ (`@LIBC_R`).
 */
@AutoService(ZstdBundle::class)
class TurnipZstdBundle : ZstdBundle by Spec {
    internal object Spec : ZstdBundle {
        override val id: String = "vulkan-turnip"
        override val version: String = "26.0.0-rc08"
        override val assetPath: String = "graphics/vulkan/turnip.tar.zst"
        override val maxWindowLog: Int = 25
        override val requiredFiles: List<String> = listOf("vulkan.ad07xx.so", "vulkan.ad08xx.so")
    }
}

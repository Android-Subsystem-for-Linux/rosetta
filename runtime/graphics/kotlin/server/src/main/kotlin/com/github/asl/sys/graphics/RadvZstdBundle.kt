package com.github.asl.sys.graphics

import com.github.asl.foundation.io.ZstdBundle
import com.google.auto.service.AutoService

/**
 * Mesa RADV (Samsung Exynos Xclipse `sgpu`) [ZstdBundle] SPI shipped in optional `split_graphics`.
 *
 * Declares `radv.tar.zst` containing `vulkan.radeon.so` (Mesa 27.0.0-devel / `JimVulkan v1.9.5`)
 * for on-demand atomic extraction via [com.github.asl.foundation.io.ZstdBundles.ensureReady] and
 * orphan cleanup via [com.github.asl.foundation.io.ZstdBundles.pruneOrphans]. Requires Android API
 * 30+ (`@LIBC_R`).
 */
@AutoService(ZstdBundle::class)
class RadvZstdBundle : ZstdBundle by Spec {
    internal object Spec : ZstdBundle {
        override val id: String = "vulkan-radv"
        override val version: String = "27.0.0-1fb017b"
        override val assetPath: String = "graphics/vulkan/radv.tar.zst"
        override val maxWindowLog: Int = 25
        override val requiredFiles: List<String> = listOf("vulkan.radeon.so")
    }
}

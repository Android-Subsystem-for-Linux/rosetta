package com.github.asl.sys.graphics

import com.github.asl.foundation.io.ZstdBundle
import com.google.auto.service.AutoService

/**
 * Mesa Turnip (Adreno 6xx/7xx/8xx) [ZstdBundle] SPI shipped in optional `split_graphics`.
 *
 * Declares `turnip.tar.zst` containing unified `libvulkan_freedreno.so` (Mesa 26.3.0-devel /
 * `faux123 v1.3.1`, Adreno 6xx/7xx/8xx) for on-demand atomic extraction via
 * [com.github.asl.foundation.io.ZstdBundles.ensureReady] and orphan cleanup via
 * [com.github.asl.foundation.io.ZstdBundles.pruneOrphans]. Requires Android API 30+ (`@LIBC_R`).
 */
@AutoService(ZstdBundle::class)
class TurnipZstdBundle : ZstdBundle by Spec {
    internal object Spec : ZstdBundle {
        override val id: String = "vulkan-turnip"
        override val version: String = "faux123-1.3.1-32dfa03f0d"
        override val assetPath: String = "graphics/vulkan/turnip.tar.zst"
        override val maxWindowLog: Int = 25
        override val requiredFiles: List<String> = listOf("libvulkan_freedreno.so")
    }
}

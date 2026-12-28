package com.github.asl.sys.graphics

import com.github.asl.foundation.io.ZstdBundle
import com.google.auto.service.AutoService

/**
 * Mesa PanVK (Arm Mali v10+ `mali_kbase`) [ZstdBundle] SPI shipped in optional `split_graphics`.
 *
 * Declares `panvk.tar.zst` containing `libvulkan_panfrost.so` for on-demand atomic extraction via
 * [com.github.asl.foundation.io.ZstdBundles.ensureReady] and orphan cleanup via
 * [com.github.asl.foundation.io.ZstdBundles.pruneOrphans]. Supports Android API 29+.
 */
@AutoService(ZstdBundle::class)
class PanvkZstdBundle : ZstdBundle by Spec {
    internal object Spec : ZstdBundle {
        override val id: String = "vulkan-panvk"
        override val version: String = "27.0.0-521d5e60aa"
        override val assetPath: String = "graphics/vulkan/panvk.tar.zst"
        override val maxWindowLog: Int = 25
        override val requiredFiles: List<String> = listOf("libvulkan_panfrost.so")
    }
}

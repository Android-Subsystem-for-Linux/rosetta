package com.github.asl.foundation.io

/**
 * SPI implemented by any base or Split APK module that ships a solid `.tar.zst` archive in
 * `assets/` for on-demand atomic extraction into `<noBackupFilesDir>/zstd-bundles/<id>/<version>/`.
 *
 * Consumers call [ZstdBundles.ensureReady] with their bundle descriptor on first use; registering
 * the class with `@AutoService(ZstdBundle::class)` allows the host app's cleanup task calling
 * [ZstdBundles.pruneOrphans] to reclaim extracted directories left behind after a Split APK is
 * uninstalled.
 */
interface ZstdBundle {
    /** Stable identifier used as the bundle directory name under `no_backup/zstd-bundles/`. */
    val id: String

    /** Version key used to isolate upgrades and prune superseded sibling directories. */
    val version: String

    /** Path of the uncompressed `.tar.zst` archive under APK/Split `assets/`. */
    val assetPath: String

    /** Member filenames required to treat the extracted bundle directory as intact. */
    val requiredFiles: Collection<String>

    /** Maximum Zstd sliding window log permitted when streaming this archive. */
    val maxWindowLog: Int get() = ZstdTarExtractor.DEFAULT_MAX_WINDOW_LOG
}

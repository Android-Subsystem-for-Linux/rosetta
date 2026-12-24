package com.github.asl.foundation.io

/**
 * SPI implemented by any base or Split APK module that ships a solid `.tar.zst` archive in
 * `assets/` to be atomically extracted during startup into
 * `<noBackupFilesDir>/zstd-bundles/<id>/<version>/`.
 *
 * Register implementations with `@AutoService(ZstdBundle::class)`; discovery spans base and
 * Split APKs via [com.github.asl.foundation.split.ApkServiceLoader]. Extraction is completely
 * decoupled from native library loading ([NativeLibraryLoader]).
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

    /** Whether extracted members should be added to [NativeLibraryLoader]'s `SoLoader` search path. */
    val containsNativeLibs: Boolean get() = true

    /** Maximum Zstd sliding window log permitted when streaming this archive. */
    val maxWindowLog: Int get() = ZstdTarExtractor.DEFAULT_MAX_WINDOW_LOG

    /** Optional device/environment filter; returning `false` skips extraction on this device. */
    fun isApplicable(): Boolean = true
}

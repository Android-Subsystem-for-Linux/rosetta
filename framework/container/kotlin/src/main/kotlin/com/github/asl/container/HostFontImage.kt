package com.github.asl.container

/**
 * SPI for contributing a read-only bundled host font EROFS image to containers that opt into
 * `dev.asl.fonts` (or enable graphics). Each discovered provider is mounted read-only at
 * `/mnt/asl/opt/fonts/host/<id>` inside the guest.
 */
interface HostFontImage {
    /** Stable single-segment directory name mounted under `/mnt/asl/opt/fonts/host/<id>`. */
    val id: String

    /** APK asset path of the uncompressed `ZIP_STORED` EROFS image (e.g. `"fonts.erofs"`). */
    val imageName: String
}

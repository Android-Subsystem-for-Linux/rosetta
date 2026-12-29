package com.github.asl.container

/**
 * SPI for contributing a read-only bundled host font EROFS image to containers that opt into
 * `dev.asl.fonts` (or enable graphics). Each discovered provider is mounted read-only at
 * `/mnt/asl/opt/fonts/host/<id>` inside the guest.
 */
interface HostFontImage {
    /** Stable single-segment directory name mounted under `/mnt/asl/opt/fonts/host/<id>`. */
    val id: String

    /** Logical EROFS image name mapped to `lib/arm64-v8a/libasl.erofs.<dotted>.so` (e.g. `"fonts.erofs"`). */
    val imageName: String
}

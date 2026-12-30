package com.github.asl.foundation.io

/**
 * Filesystem path and byte range `[offset .. offset + length)` of a raw EROFS image inside an APK
 * archive, an extracted native library, or a staged cache file.
 */
data class AssetSliceLocation(val path: String, val offset: Long, val length: Long)

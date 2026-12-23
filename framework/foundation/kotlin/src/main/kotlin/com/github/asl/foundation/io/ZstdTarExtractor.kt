package com.github.asl.foundation.io

import android.content.res.AssetManager
import android.os.ParcelFileDescriptor
import com.github.asl.foundation.bindings.ZstdTarException
import com.github.asl.foundation.bindings.extractZstdTarFromFd
import java.io.File
import java.io.IOException

/**
 * Streaming `.tar.zst` extractor backed by `libasl.foundation.jni.so` + `libzstd.so`.
 *
 * Supports solid `--long` archives (up to 32 MiB window by default via `maxWindowLog = 25`),
 * streaming directly from a sliced [ParcelFileDescriptor] (such as an uncompressed APK
 * [android.content.res.AssetFileDescriptor]) and atomically writing only matching single-segment
 * regular files while discarding unmatched members in-stream.
 */
object ZstdTarExtractor {
    const val DEFAULT_MAX_WINDOW_LOG = 25

    /**
     * Extracts matching regular files from `[startOffset .. startOffset + length)` of [source] into
     * [destDir]. When [allowedNames] is empty, all regular files in the archive are extracted.
     * Setting [readOnly] applies mode `0400` via `fchmod` before syncing and persisting each file.
     */
    @Throws(IOException::class)
    fun extract(
        source: ParcelFileDescriptor,
        startOffset: Long,
        length: Long,
        destDir: File,
        allowedNames: Set<String> = emptySet(),
        maxWindowLog: Int = DEFAULT_MAX_WINDOW_LOG,
        readOnly: Boolean = false,
    ): List<String> {
        require(startOffset >= 0L) { "Negative startOffset: $startOffset" }
        require(length >= 0L) { "Negative length: $length" }
        require(maxWindowLog in 10..27) { "maxWindowLog out of range: $maxWindowLog" }
        return try {
            extractZstdTarFromFd(
                sourceFd = source.fd,
                startOffset = startOffset.toULong(),
                length = length.toULong(),
                destDir = destDir.absolutePath,
                allowedNames = allowedNames.sorted(),
                maxWindowLog = maxWindowLog.toUInt(),
                readOnly = readOnly,
            )
        } catch (error: ZstdTarException.InvalidArgument) {
            throw IllegalArgumentException("extract($destDir): ${error.detail}", error)
        } catch (error: ZstdTarException.Corrupt) {
            throw IOException("extract($destDir): ${error.detail}", error)
        } catch (error: ZstdTarException.Io) {
            throw IOException("extract($destDir) (errno=${error.errno}): ${error.detail}", error)
        }
    }

    /** Extracts matching regular files from an uncompressed (`ZIP_STORED`) APK `.tar.zst` asset. */
    @Throws(IOException::class)
    fun extractAsset(
        assets: AssetManager,
        assetPath: String,
        destDir: File,
        allowedNames: Set<String> = emptySet(),
        maxWindowLog: Int = DEFAULT_MAX_WINDOW_LOG,
        readOnly: Boolean = false,
    ): List<String> = assets.openFd(assetPath).use { afd ->
        if (afd.length < 0L) {
            throw IOException("Asset $assetPath has unknown length")
        }
        extract(
            source = afd.parcelFileDescriptor,
            startOffset = afd.startOffset,
            length = afd.length,
            destDir = destDir,
            allowedNames = allowedNames,
            maxWindowLog = maxWindowLog,
            readOnly = readOnly,
        )
    }
}

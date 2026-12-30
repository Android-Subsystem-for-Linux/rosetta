package com.github.asl.foundation.io

import com.github.asl.foundation.bindings.ZipInspectException
import com.github.asl.foundation.bindings.locateApkErofsPayload
import com.github.asl.foundation.bindings.locateElfErofsPayload
import com.github.asl.foundation.bindings.scanApkErofsEntries
import java.io.File
import java.io.FileNotFoundException
import java.io.FileOutputStream
import java.io.IOException
import java.nio.channels.FileChannel

/**
 * Maps logical EROFS image names to `lib/arm64-v8a/libasl.erofs.<dotted>.so` and delegates
 * `ZIP_STORED` APK + ELF64 `PT_NOTE(ASL_EROFS)` parsing to `libasl.foundation.jni.so`
 * (`zip` + `goblin`).
 */
internal object ApkErofsLocator {
    const val NATIVE_LIB_ABI = "arm64-v8a"
    const val SO_NAME_PREFIX = "libasl.erofs."
    const val SO_NAME_SUFFIX = ".so"

    private const val LOGICAL_SUFFIX = ".erofs"
    private val SEGMENT_PATTERN = Regex("^[A-Za-z0-9_-]+$")

    data class ErofsPayloadRange(val offset: Long, val size: Long)

    data class ApkErofsLocation(
        val entryDataOffset: Long,
        val entryLfhOffset: Long,
        val entrySize: Long,
        val entryCrc32: Long,
        val payloadOffset: Long,
        val payloadSize: Long,
    )

    /** Validates a bijective logical EROFS image name (no dots inside path stems). */
    fun validateImageName(imageName: String) {
        require(imageName.endsWith(LOGICAL_SUFFIX)) {
            "EROFS image name must end with $LOGICAL_SUFFIX: $imageName"
        }
        val stem = imageName.removeSuffix(LOGICAL_SUFFIX)
        require(stem.isNotEmpty()) { "EROFS image name stem is empty: $imageName" }
        for (segment in stem.split('/')) {
            require(SEGMENT_PATTERN.matches(segment)) {
                "Invalid EROFS image name segment '$segment' in '$imageName'"
            }
        }
    }

    fun soFileName(imageName: String): String {
        validateImageName(imageName)
        val dotted = imageName.removeSuffix(LOGICAL_SUFFIX).replace('/', '.')
        return "$SO_NAME_PREFIX$dotted$SO_NAME_SUFFIX"
    }

    fun apkEntryName(imageName: String): String = "lib/$NATIVE_LIB_ABI/${soFileName(imageName)}"

    /** Returns all `lib/arm64-v8a/libasl.erofs.*.so` entry names in [apkFile]. */
    @Throws(IOException::class)
    fun scanErofsEntries(apkFile: File): Set<String> =
        mapNative("scanErofsEntries(${apkFile.path})") {
            LinkedHashSet(scanApkErofsEntries(apkFile.absolutePath))
        }

    /**
     * Locates `ZIP_STORED` [entryName] in [apkFile] and validates its embedded ELF64
     * `PT_NOTE(ASL_EROFS)` payload range. Non-`STORED` (e.g. `DEFLATED`) entries throw
     * [IOException].
     */
    @Throws(IOException::class)
    fun locateApkPayload(apkFile: File, entryName: String): ApkErofsLocation =
        mapNative("locateApkPayload(${apkFile.path}, $entryName)") {
            val raw = locateApkErofsPayload(apkFile.absolutePath, entryName)
            ApkErofsLocation(
                entryDataOffset = checkedLong(raw.entryDataOffset, "entryDataOffset"),
                entryLfhOffset = checkedLong(raw.entryLfhOffset, "entryLfhOffset"),
                entrySize = checkedLong(raw.entrySize, "entrySize"),
                entryCrc32 = raw.entryCrc32.toLong() and 0xFFFF_FFFFL,
                payloadOffset = checkedLong(raw.payloadOffset, "payloadOffset"),
                payloadSize = checkedLong(raw.payloadSize, "payloadSize"),
            )
        }

    /** Locates and validates the embedded EROFS payload inside an extracted `.so` file. */
    @Throws(IOException::class)
    fun locateElfPayload(soFile: File): ErofsPayloadRange =
        mapNative("locateElfPayload(${soFile.path})") {
            val raw = locateElfErofsPayload(soFile.absolutePath)
            ErofsPayloadRange(
                offset = checkedLong(raw.offset, "payloadOffset"),
                size = checkedLong(raw.size, "payloadSize"),
            )
        }

    @Throws(IOException::class)
    fun extractFileSlice(
        src: FileChannel,
        startOffset: Long,
        length: Long,
        destTemp: File,
        label: String,
    ): Long {
        FileOutputStream(destTemp).use { output ->
            val dst = output.channel
            var copied = 0L
            while (copied < length) {
                val n = src.transferTo(startOffset + copied, length - copied, dst)
                if (n <= 0L) {
                    throw IOException("Short transfer for $label at $copied/$length")
                }
                copied += n
            }
            return copied
        }
    }

    private fun checkedLong(value: ULong, field: String): Long {
        if (value > Long.MAX_VALUE.toULong()) {
            throw IOException("$field overflows signed Long: $value")
        }
        return value.toLong()
    }

    private inline fun <T> mapNative(op: String, block: () -> T): T = try {
        block()
    } catch (error: ZipInspectException.NotFound) {
        throw FileNotFoundException("$op: entry ${error.entry} missing").apply { initCause(error) }
    } catch (error: ZipInspectException.InvalidArgument) {
        throw IllegalArgumentException("$op: ${error.detail}", error)
    } catch (error: ZipInspectException.InvalidArchive) {
        throw IOException("$op: ${error.detail}", error)
    } catch (error: ZipInspectException.ForbiddenSymlink) {
        throw IOException("$op: forbidden symlink ${error.entry}", error)
    } catch (error: ZipInspectException.Io) {
        throw IOException("$op (errno=${error.errno}): ${error.detail}", error)
    }
}

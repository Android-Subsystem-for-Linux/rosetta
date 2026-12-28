package com.github.asl.sys.graphics

import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import java.util.zip.ZipFile
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Reads and safely unpacks custom Vulkan driver packages (`.zip`/`.adpkg`) or raw ELF64 `.so`
 * files into a staging directory.
 */
internal object VulkanDriverPackageReader {
    @Serializable
    data class DriverMeta(
        val name: String? = null,
        val description: String? = null,
        val driverVersion: String? = null,
        val author: String? = null,
        val vendor: String? = null,
        val libraryName: String? = null,
        val minApi: Int? = null,
    )

    data class StagedDriver(val libraryName: String, val meta: DriverMeta?)

    private enum class ImportKind { ZIP, ELF }

    private const val META_FILE_NAME = "meta.json"
    private const val DEFAULT_RAW_LIB_NAME = "driver.so"
    private const val COPY_BUFFER_BYTES = 64 * 1024
    private const val MAX_META_BYTES = 1024L * 1024L
    private const val HEX_16_BYTES = 8
    private const val EOCD_SIG = 0x06054b50
    private const val CD_SIG = 0x02014b50
    private const val EOCD_MIN_BYTES = 22
    private const val MAX_ZIP_COMMENT_BYTES = 65_535
    private const val CD_HEADER_BYTES = 46
    private const val UNIX_HOST_OS = 3
    private const val POSIX_TYPE_MASK = 0xF000
    private const val POSIX_SYMLINK = 0xA000

    private val ZIP_MAGIC = byteArrayOf(0x50, 0x4B, 0x03, 0x04)
    private val ELF_MAGIC = byteArrayOf(0x7F, 0x45, 0x4C, 0x46)
    private val JSON = Json { ignoreUnknownKeys = true }

    fun stage(sourceFile: File, stagingDir: File, displayName: String): StagedDriver {
        validateSourceFile(sourceFile, displayName)
        return when (detectFileKind(sourceFile, displayName)) {
            ImportKind.ZIP -> extractZipPackage(sourceFile, stagingDir, displayName)
            ImportKind.ELF -> copyRawElf(sourceFile, stagingDir, displayName)
        }
    }

    fun sha256Hex16(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(COPY_BUFFER_BYTES)
        file.inputStream().use { input ->
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                digest.update(buffer, 0, read)
            }
        }
        return digest.digest().toHexString(0, HEX_16_BYTES)
    }

    fun isSafeName(name: String): Boolean = name.isNotEmpty() &&
        name != "." &&
        name != ".." &&
        '/' !in name &&
        '\\' !in name &&
        '\u0000' !in name

    private fun validateSourceFile(sourceFile: File, displayName: String) {
        require(sourceFile.isFile) { "Import file does not exist for '$displayName'" }
        val size = sourceFile.length()
        require(size > 0L) { "Import file '$displayName' is empty" }
        require(size <= VulkanDriverCatalog.MAX_IMPORT_BYTES) {
            "Import file '$displayName' is $size bytes, exceeding limit " +
                "${VulkanDriverCatalog.MAX_IMPORT_BYTES}"
        }
    }

    private fun detectFileKind(file: File, displayName: String): ImportKind {
        val magic = ByteArray(4)
        val read = file.inputStream().use { it.read(magic) }
        if (read == 4 && magic.contentEquals(ZIP_MAGIC)) return ImportKind.ZIP
        if (read == 4 && magic.contentEquals(ELF_MAGIC)) return ImportKind.ELF
        throw IllegalArgumentException(
            "Unsupported driver format for '$displayName': expected ZIP (.adpkg/.zip) or " +
                "ELF64 shared library (.so)",
        )
    }

    private fun extractZipPackage(
        zipFile: File,
        stagingDir: File,
        displayName: String,
    ): StagedDriver {
        assertNoZipSymlinks(zipFile, displayName)
        var entryCount = 0
        var totalBytes = 0L
        val seenNames = HashSet<String>()
        ZipFile(zipFile).use { zip ->
            val entries = zip.entries()
            while (entries.hasMoreElements()) {
                val entry = entries.nextElement()
                entryCount++
                require(entryCount <= VulkanDriverCatalog.MAX_ZIP_ENTRIES) {
                    "Archive '$displayName' exceeds maximum entry count " +
                        "(${VulkanDriverCatalog.MAX_ZIP_ENTRIES})"
                }
                val name = entry.name
                require(!entry.isDirectory && isSafeName(name)) {
                    "Archive '$displayName' must contain flat root files only; rejected '$name'"
                }
                require(seenNames.add(name)) {
                    "Archive '$displayName' contains duplicate entry '$name'"
                }
                val target = File(stagingDir, name)
                zip.getInputStream(entry).use { input ->
                    totalBytes = copyBounded(
                        input = input,
                        outputFile = target,
                        alreadyWritten = totalBytes,
                        maxTotalBytes = VulkanDriverCatalog.MAX_IMPORT_BYTES,
                        label = "$displayName:$name",
                    )
                }
            }
        }
        val meta = readDriverMeta(File(stagingDir, META_FILE_NAME), displayName)
        val libraryName = selectPrimaryLibrary(stagingDir, meta, displayName)
        return StagedDriver(libraryName = libraryName, meta = meta)
    }

    private fun copyRawElf(sourceFile: File, stagingDir: File, displayName: String): StagedDriver {
        val candidate = displayName.substringAfterLast('/').substringAfterLast('\\').trim()
        val libraryName = if (
            candidate.endsWith(".so", ignoreCase = true) && isSafeName(candidate)
        ) {
            candidate
        } else {
            DEFAULT_RAW_LIB_NAME
        }
        val target = File(stagingDir, libraryName)
        sourceFile.inputStream().use { input ->
            copyBounded(
                input = input,
                outputFile = target,
                alreadyWritten = 0L,
                maxTotalBytes = VulkanDriverCatalog.MAX_IMPORT_BYTES,
                label = displayName,
            )
        }
        return StagedDriver(libraryName = libraryName, meta = null)
    }

    private fun readDriverMeta(metaFile: File, displayName: String): DriverMeta? {
        if (!metaFile.isFile) return null
        require(metaFile.length() <= MAX_META_BYTES) {
            "Archive '$displayName' meta.json exceeds $MAX_META_BYTES bytes"
        }
        val raw = metaFile.readText(Charsets.UTF_8)
        return try {
            JSON.decodeFromString<DriverMeta>(raw)
        } catch (error: Exception) {
            throw IllegalArgumentException(
                "Invalid meta.json in '$displayName': ${error.message}",
                error,
            )
        }
    }

    private fun selectPrimaryLibrary(
        stagingDir: File,
        meta: DriverMeta?,
        displayName: String,
    ): String {
        val requested = meta?.libraryName?.trim().orEmpty()
        if (requested.isNotEmpty()) {
            require(isSafeName(requested)) {
                "Invalid meta.json libraryName '$requested' in '$displayName'"
            }
            require(requested.endsWith(".so", ignoreCase = true)) {
                "meta.json libraryName '$requested' in '$displayName' must end with '.so'"
            }
            val file = File(stagingDir, requested)
            require(file.isFile && file.length() > 0L) {
                "Library '$requested' declared in meta.json is missing or empty in '$displayName'"
            }
            return requested
        }
        val soFiles = stagingDir.listFiles()
            ?.filter { it.isFile && it.name.endsWith(".so", ignoreCase = true) }
            .orEmpty()
        require(soFiles.size == 1) {
            "Archive '$displayName' without meta.json.libraryName must contain exactly one .so " +
                "(found ${soFiles.size})"
        }
        return soFiles.single().name
    }

    private fun assertNoZipSymlinks(zipFile: File, displayName: String) {
        RandomAccessFile(zipFile, "r").use { raf ->
            val fileLen = raf.length()
            require(fileLen >= EOCD_MIN_BYTES) { "Truncated ZIP archive: '$displayName'" }
            val searchStart = maxOf(0L, fileLen - EOCD_MIN_BYTES - MAX_ZIP_COMMENT_BYTES)
            val tail = ByteArray((fileLen - searchStart).toInt())
            raf.seek(searchStart)
            raf.readFully(tail)
            val buf = ByteBuffer.wrap(tail).order(ByteOrder.LITTLE_ENDIAN)
            val eocdPos = findEocdOffset(buf, tail.size, displayName)
            val totalEntries = buf.getShort(eocdPos + 10).toInt() and 0xFFFF
            val cdOffset = buf.getInt(eocdPos + 16).toLong() and 0xFFFFFFFFL
            require(totalEntries != 0xFFFF && cdOffset != 0xFFFFFFFFL) {
                "Unsupported ZIP64 archive: '$displayName'"
            }
            require(totalEntries <= VulkanDriverCatalog.MAX_ZIP_ENTRIES) {
                "Archive '$displayName' exceeds maximum entry count " +
                    "(${VulkanDriverCatalog.MAX_ZIP_ENTRIES})"
            }
            scanCentralDirectoryForSymlinks(raf, cdOffset, totalEntries, fileLen, displayName)
        }
    }

    private fun findEocdOffset(buf: ByteBuffer, tailLen: Int, displayName: String): Int {
        for (pos in tailLen - EOCD_MIN_BYTES downTo 0) {
            if (buf.getInt(pos) == EOCD_SIG) {
                val commentLen = buf.getShort(pos + 20).toInt() and 0xFFFF
                if (pos + EOCD_MIN_BYTES + commentLen == tailLen) return pos
            }
        }
        throw IllegalArgumentException("Missing ZIP end-of-central-directory: '$displayName'")
    }

    private fun scanCentralDirectoryForSymlinks(
        raf: RandomAccessFile,
        cdOffset: Long,
        totalEntries: Int,
        fileLen: Long,
        displayName: String,
    ) {
        var cursor = cdOffset
        val header = ByteArray(CD_HEADER_BYTES)
        val headerBuf = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
        repeat(totalEntries) {
            require(cursor + CD_HEADER_BYTES <= fileLen) {
                "Truncated ZIP central directory in '$displayName'"
            }
            raf.seek(cursor)
            raf.readFully(header)
            require(headerBuf.getInt(0) == CD_SIG) {
                "Corrupt ZIP central directory signature in '$displayName'"
            }
            val versionMadeBy = headerBuf.getShort(4).toInt() and 0xFFFF
            val nameLen = headerBuf.getShort(28).toInt() and 0xFFFF
            val extraLen = headerBuf.getShort(30).toInt() and 0xFFFF
            val commentLen = headerBuf.getShort(32).toInt() and 0xFFFF
            val extAttrs = headerBuf.getInt(38)
            val nameEnd = cursor + CD_HEADER_BYTES + nameLen
            require(nameEnd <= fileLen) { "Truncated ZIP entry name in '$displayName'" }
            val hostOs = (versionMadeBy ushr 8) and 0xFF
            val posixType = (extAttrs ushr 16) and POSIX_TYPE_MASK
            if (hostOs == UNIX_HOST_OS && posixType == POSIX_SYMLINK) {
                val nameBytes = ByteArray(nameLen)
                raf.readFully(nameBytes)
                val name = nameBytes.decodeToString()
                throw IllegalArgumentException(
                    "Archive '$displayName' contains forbidden symlink entry '$name'",
                )
            }
            cursor = nameEnd + extraLen + commentLen
        }
    }

    private fun copyBounded(
        input: InputStream,
        outputFile: File,
        alreadyWritten: Long,
        maxTotalBytes: Long,
        label: String,
    ): Long {
        val buffer = ByteArray(COPY_BUFFER_BYTES)
        var total = alreadyWritten
        FileOutputStream(outputFile).use { output ->
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                total += read
                require(total <= maxTotalBytes) {
                    "Payload '$label' exceeds maximum allowed size ($maxTotalBytes bytes)"
                }
                output.write(buffer, 0, read)
            }
        }
        return total
    }
}

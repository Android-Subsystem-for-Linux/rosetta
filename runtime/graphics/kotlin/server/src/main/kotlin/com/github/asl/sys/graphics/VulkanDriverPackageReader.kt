package com.github.asl.sys.graphics

import com.github.asl.foundation.io.ZipArchiveInspector
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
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
        ZipArchiveInspector.assertNoSymlinks(
            zipFile = zipFile,
            maxEntries = VulkanDriverCatalog.MAX_ZIP_ENTRIES,
            displayName = displayName,
        )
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

package com.github.asl.foundation.io

import com.github.asl.foundation.bindings.ElfInspectException
import com.github.asl.foundation.bindings.inspectElf64SharedLibrary
import java.io.File
import java.io.IOException

/**
 * Inspects ELF64 little-endian AArch64 shared libraries via `libasl.foundation.jni.so` (`goblin`).
 */
object Elf64Inspector {
    data class SharedLibraryInfo(
        val fileSize: Long,
        val minLoadAlign: Long,
        val is16KbAligned: Boolean,
        val soname: String?,
        val neededLibraries: List<String>,
        val missingExports: List<String>,
    )

    @Throws(IOException::class)
    fun inspectSharedLibrary(
        file: File,
        requiredExports: List<String> = emptyList(),
    ): SharedLibraryInfo {
        val path = file.absolutePath
        val raw = try {
            inspectElf64SharedLibrary(path = path, requiredExports = requiredExports)
        } catch (error: ElfInspectException.InvalidArgument) {
            throw IllegalArgumentException("inspectSharedLibrary($path): ${error.detail}", error)
        } catch (error: ElfInspectException.InvalidElf) {
            throw IOException("inspectSharedLibrary($path): ${error.detail}", error)
        } catch (error: ElfInspectException.Io) {
            throw IOException(
                "inspectSharedLibrary($path) (errno=${error.errno}): ${error.detail}",
                error,
            )
        }
        return SharedLibraryInfo(
            fileSize = raw.fileSize.toLong(),
            minLoadAlign = raw.minLoadAlign.toLong(),
            is16KbAligned = raw.is16kbAligned,
            soname = raw.soname,
            neededLibraries = raw.neededLibraries,
            missingExports = raw.missingExports,
        )
    }
}

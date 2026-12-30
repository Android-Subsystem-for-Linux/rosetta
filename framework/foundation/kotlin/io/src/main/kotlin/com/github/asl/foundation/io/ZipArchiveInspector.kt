package com.github.asl.foundation.io

import com.github.asl.foundation.bindings.ZipInspectException
import com.github.asl.foundation.bindings.verifyZipNoSymlinks
import java.io.File
import java.io.IOException

/**
 * Inspects ZIP/APK archives via `libasl.foundation.jni.so` (workspace `zip` crate).
 */
object ZipArchiveInspector {
    /**
     * Verifies that [zipFile] is a valid ZIP archive with at most [maxEntries] entries and
     * contains no POSIX symlink entries (`S_IFLNK`).
     *
     * Throws [IllegalArgumentException] if the archive is malformed, exceeds [maxEntries], or
     * contains a symlink; throws [IOException] on underlying host file I/O errors.
     */
    @Throws(IOException::class)
    fun assertNoSymlinks(zipFile: File, maxEntries: Int, displayName: String = zipFile.name) {
        require(maxEntries >= 0) { "Negative maxEntries: $maxEntries" }
        try {
            verifyZipNoSymlinks(zipPath = zipFile.absolutePath, maxEntries = maxEntries.toUInt())
        } catch (error: ZipInspectException.ForbiddenSymlink) {
            throw IllegalArgumentException(
                "Archive '$displayName' contains forbidden symlink entry '${error.entry}'",
                error,
            )
        } catch (error: ZipInspectException.InvalidArchive) {
            throw IllegalArgumentException(
                "Invalid ZIP archive '$displayName': ${error.detail}",
                error,
            )
        } catch (error: ZipInspectException.InvalidArgument) {
            throw IllegalArgumentException(
                "Invalid ZIP archive '$displayName': ${error.detail}",
                error,
            )
        } catch (error: ZipInspectException.NotFound) {
            throw IllegalArgumentException(
                "Archive '$displayName' missing entry '${error.entry}'",
                error,
            )
        } catch (error: ZipInspectException.Io) {
            throw IOException(
                "Reading ZIP archive '$displayName' failed (errno=${error.errno}): ${error.detail}",
                error,
            )
        }
    }
}

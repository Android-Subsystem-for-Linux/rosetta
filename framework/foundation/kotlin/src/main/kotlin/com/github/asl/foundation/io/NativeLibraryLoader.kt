// Licensed under GNU AGPL-3.0 with the Hardware Acceleration Runtime Linking Exception;
// see LICENSE and LICENSE-EXCEPTION in the repository root.

package com.github.asl.foundation.io

import com.facebook.soloader.DirectorySoSource
import com.facebook.soloader.SoLoader
import com.github.asl.foundation.os.AppGlobals
import java.io.File

/**
 * Process-scoped native library loader backed by [SoLoader], decoupled from archive extraction.
 *
 * Lazily initializes [SoLoader] once per process with backup extraction disabled and system
 * namespace fallback enabled, registers any ready [ZstdBundle] native directories as
 * [DirectorySoSource]s (`RESOLVE_DEPENDENCIES`), and loads requested libraries by short name.
 */
object NativeLibraryLoader {
    private val lock = Any()
    private var initialized = false
    private val mountedDirs = HashSet<String>()

    /** Loads one or more native libraries by short name (without `lib` prefix or `.so` suffix). */
    fun load(vararg shortNames: String) {
        mountDirectories(ZstdBundles.readyNativeDirs())
        for (name in shortNames) {
            SoLoader.loadLibrary(name)
        }
    }

    internal fun mountDirectories(dirs: Iterable<File>) {
        synchronized(lock) {
            if (!initialized) {
                SoLoader.init(
                    AppGlobals.application,
                    SoLoader.SOLOADER_DISABLE_BACKUP_SOSOURCE or
                        SoLoader.SOLOADER_ENABLE_SYSTEM_FALLBACK,
                )
                initialized = true
            }
            for (dir in dirs) {
                val canonical = dir.canonicalFile
                if (canonical.path !in mountedDirs) {
                    SoLoader.prependSoSource(
                        DirectorySoSource(canonical, DirectorySoSource.RESOLVE_DEPENDENCIES),
                    )
                    mountedDirs.add(canonical.path)
                }
            }
        }
    }
}

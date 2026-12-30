package com.github.asl.container

import com.github.asl.foundation.io.HexIds
import java.io.File

/**
 * Deterministic host runtime socket directory derivations shared across Kotlin container drivers,
 * matching Go `framework/container/go/mountspec.ContainerSocketDir`
 * (`<dataDir>/run/<kind>/<sha256(containerId)[0..16]>`).
 */
object ContainerPaths {
    fun containerKey(containerId: String): String {
        require(containerId.isNotEmpty()) { "containerId must not be empty" }
        return HexIds.sha256Hex16(containerId)
    }

    fun runDirectory(dataDir: File, kind: String): File = File(dataDir, "run/$kind")

    fun containerSocketDirectoryForKey(dataDir: File, kind: String, containerKey: String): File =
        File(runDirectory(dataDir, kind), containerKey)

    fun containerSocketDirectory(dataDir: File, kind: String, containerId: String): File =
        containerSocketDirectoryForKey(dataDir, kind, containerKey(containerId))
}

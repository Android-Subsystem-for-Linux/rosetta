package com.github.asl.sys.inference

import com.github.asl.container.ContainerPaths
import java.io.File

/**
 * Shared path derivations for per-container inference runtime directories, matching
 * `framework/container/go/mountspec.ContainerSocketDir` (`SHA-256(containerId)` first 8 bytes =
 * 16 lowercase hex chars).
 */
object InferencePaths {
    private val HEX_KEY_REGEX = Regex("^[0-9a-f]{16}$")

    fun containerKey(containerId: String): String = ContainerPaths.containerKey(containerId)

    fun runRoot(dataDir: File): File = ContainerPaths.runDirectory(dataDir, "inference")

    fun modelsRoot(dataDir: File): File = File(runRoot(dataDir), "models")

    fun socketDirectory(dataDir: File, containerId: String): File =
        ContainerPaths.containerSocketDirectory(dataDir, "inference", containerId)

    fun socketDirectoryForKey(dataDir: File, containerKey: String): File =
        ContainerPaths.containerSocketDirectoryForKey(dataDir, "inference", containerKey)

    fun grpcSocketFileForKey(dataDir: File, containerKey: String): File =
        File(File(socketDirectoryForKey(dataDir, containerKey), "s"), "grpc.sock")

    fun dbusSocketFileForKey(dataDir: File, containerKey: String): File =
        File(socketDirectoryForKey(dataDir, containerKey), "dbus.sock")

    fun modelsDirectory(dataDir: File, containerId: String): File =
        modelsDirectoryForKey(dataDir, containerKey(containerId))

    fun modelsDirectoryForKey(dataDir: File, containerKey: String): File =
        File(modelsRoot(dataDir), containerKey)

    fun stagingRoot(codeCacheDir: File): File = File(codeCacheDir, "inference/staging")

    fun stagingDirectory(codeCacheDir: File, containerId: String): File =
        File(stagingRoot(codeCacheDir), containerKey(containerId))

    fun hasContainerState(dataDir: File, containerId: String): Boolean =
        socketDirectory(dataDir, containerId).exists() ||
            modelsDirectory(dataDir, containerId).exists()

    /**
     * Scans `<dataDir>/run/inference/` for live `<hex16>/s` directories belonging to running
     * containers so a freshly respawned `InferenceService` (e.g. after Android LMK) re-binds them.
     */
    fun scanActiveContainerKeys(dataDir: File): List<String> = runRoot(dataDir)
        .listFiles()
        .orEmpty()
        .asSequence()
        .filter { dir ->
            dir.isDirectory && HEX_KEY_REGEX.matches(dir.name) && File(dir, "s").isDirectory
        }
        .map { it.name }
        .sorted()
        .toList()
}

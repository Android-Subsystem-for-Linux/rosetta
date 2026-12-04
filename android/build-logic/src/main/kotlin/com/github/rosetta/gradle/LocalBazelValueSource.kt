package com.github.rosetta.gradle

import java.io.ByteArrayOutputStream
import java.io.File
import java.util.concurrent.TimeUnit
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.logging.Logging
import org.gradle.api.provider.Property
import org.gradle.api.provider.ValueSource
import org.gradle.api.provider.ValueSourceParameters

/**
 * Configuration-cache-safe discovery of a suitable local `bazelisk` or version-matched `bazel`
 * executable across `PATH`, well-known platform install locations, and (on Unix) a login shell.
 */
abstract class LocalBazelValueSource : ValueSource<String, LocalBazelValueSource.Parameters> {
    interface Parameters : ValueSourceParameters {
        val expectedVersion: Property<String>
        val workspaceDir: DirectoryProperty
        val ambientPath: Property<String>
        val userHome: Property<String>
        val localAppData: Property<String>
        val programData: Property<String>
        val loginShell: Property<String>
        val osName: Property<String>
        val osArch: Property<String>
    }

    override fun obtain(): String? {
        val platform = HostPlatform.current(
            osName = parameters.osName.get(),
            osArch = parameters.osArch.get(),
        )
        val expectedVersion = parameters.expectedVersion.get()
        val workspaceDir = parameters.workspaceDir.get().asFile
        val seen = mutableSetOf<File>()

        for (dir in searchDirectories(platform)) {
            for (name in candidateNames(platform)) {
                val candidate = File(dir, name)
                val matched = acceptIfSuitable(
                    candidate = candidate,
                    seen = seen,
                    platform = platform,
                    expectedVersion = expectedVersion,
                    workspaceDir = workspaceDir,
                )
                if (matched != null) return matched
            }
        }

        if (!platform.isWindows) {
            for (candidate in discoverFromLoginShell(workspaceDir)) {
                val matched = acceptIfSuitable(
                    candidate = candidate,
                    seen = seen,
                    platform = platform,
                    expectedVersion = expectedVersion,
                    workspaceDir = workspaceDir,
                )
                if (matched != null) return matched
            }
        }

        return null
    }

    private fun acceptIfSuitable(
        candidate: File,
        seen: MutableSet<File>,
        platform: HostPlatform,
        expectedVersion: String,
        workspaceDir: File,
    ): String? {
        if (!candidate.isFile || !candidate.canExecute()) return null
        val identity = runCatching { candidate.toPath().toRealPath().toFile() }
            .getOrElse { candidate.absoluteFile }
        if (!seen.add(identity)) return null

        if (isBazelisk(candidate, identity)) return candidate.absolutePath

        if (matchesBazelVersion(candidate, platform, expectedVersion, workspaceDir)) {
            return candidate.absolutePath
        }
        return null
    }

    private fun isBazelisk(candidate: File, realFile: File): Boolean =
        candidate.name.lowercase().startsWith("bazelisk") ||
            realFile.name.lowercase().startsWith("bazelisk")

    private fun matchesBazelVersion(
        candidate: File,
        platform: HostPlatform,
        expectedVersion: String,
        workspaceDir: File,
    ): Boolean {
        val command = if (
            platform.isWindows &&
            (
                candidate.name.endsWith(".cmd", ignoreCase = true) ||
                    candidate.name.endsWith(".bat", ignoreCase = true)
                )
        ) {
            listOf("cmd.exe", "/c", candidate.absolutePath, "--version")
        } else {
            listOf(candidate.absolutePath, "--version")
        }
        val result =
            runProcess(command, workspaceDir, VERSION_PROBE_TIMEOUT_SECONDS) ?: return false
        if (result.exitCode != 0) {
            LOGGER.info(
                "Skipping unusable bazel at {} (exit code {})",
                candidate.absolutePath,
                result.exitCode,
            )
            return false
        }
        val versionPattern = Regex("^bazel\\s+${Regex.escape(expectedVersion)}(\\s|$)")
        val lines = result.output.lineSequence().map {
            it.trim()
        }.filter { it.isNotEmpty() }.toList()
        if (lines.any { versionPattern.containsMatchIn(it) }) {
            return true
        }
        LOGGER.info(
            "Skipping incompatible bazel at {} (output: '{}'; .bazelversion requires {})",
            candidate.absolutePath,
            lines.firstOrNull().orEmpty(),
            expectedVersion,
        )
        return false
    }

    private fun searchDirectories(platform: HostPlatform): List<File> {
        val raw = mutableListOf<String>()
        raw.addAll(
            parameters.ambientPath.get()
                .split(File.pathSeparator)
                .map { it.trim() }
                .filter { it.isNotEmpty() },
        )
        val home = parameters.userHome.orNull?.trim().orEmpty()
        when (platform.os) {
            HostPlatform.Os.MACOS -> {
                raw.addAll(listOf("/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"))
                if (home.isNotEmpty()) {
                    raw.addAll(listOf("$home/.local/bin", "$home/bin", "$home/go/bin"))
                }
            }

            HostPlatform.Os.LINUX -> {
                raw.addAll(listOf("/usr/local/bin", "/usr/bin", "/snap/bin"))
                if (home.isNotEmpty()) {
                    raw.addAll(
                        listOf(
                            "$home/.local/bin",
                            "$home/bin",
                            "$home/go/bin",
                            "$home/.nix-profile/bin",
                        ),
                    )
                }
            }

            HostPlatform.Os.WINDOWS -> {
                val localAppData = parameters.localAppData.orNull?.trim().orEmpty()
                if (localAppData.isNotEmpty()) {
                    raw.add("$localAppData\\Microsoft\\WinGet\\Links")
                }
                val programData = parameters.programData.orNull?.trim().orEmpty()
                if (programData.isNotEmpty()) {
                    raw.add("$programData\\chocolatey\\bin")
                }
                if (home.isNotEmpty()) {
                    raw.addAll(
                        listOf(
                            "$home\\scoop\\shims",
                            "$home\\.local\\bin",
                            "$home\\bin",
                            "$home\\go\\bin",
                        ),
                    )
                }
            }
        }
        return raw.map(::File).distinctBy { it.absolutePath }.filter { it.isDirectory }
    }

    private fun candidateNames(platform: HostPlatform): List<String> = if (platform.isWindows) {
        listOf(
            "bazelisk.exe",
            "bazelisk.cmd",
            "bazelisk.bat",
            "bazel.exe",
            "bazel.cmd",
            "bazel.bat",
        )
    } else {
        listOf("bazelisk", "bazel")
    }

    private fun discoverFromLoginShell(workspaceDir: File): List<File> {
        val preferred = parameters.loginShell.orNull?.trim()?.takeIf { path ->
            val name = File(path).name
            (name == "zsh" || name == "bash" || name == "sh") && File(path).canExecute()
        }
        val shell = listOfNotNull(preferred, "/bin/zsh", "/bin/bash", "/bin/sh")
            .distinct()
            .firstOrNull { File(it).canExecute() }
            ?: return emptyList()

        val result = runProcess(
            listOf(shell, "-lc", "command -v bazelisk 2>/dev/null; command -v bazel 2>/dev/null"),
            workspaceDir,
            SHELL_PROBE_TIMEOUT_SECONDS,
        ) ?: return emptyList()

        return result.output.lineSequence()
            .map { it.trim() }
            .filter { it.startsWith("/") }
            .distinct()
            .map(::File)
            .toList()
    }

    private fun runProcess(
        command: List<String>,
        workingDir: File,
        timeoutSeconds: Long,
    ): ProcessResult? {
        val process = runCatching {
            ProcessBuilder(command)
                .directory(workingDir)
                .redirectErrorStream(true)
                .start()
        }.getOrNull() ?: return null

        val output = ByteArrayOutputStream()
        val reader = Thread {
            runCatching { process.inputStream.copyTo(output) }
        }.apply {
            isDaemon = true
            start()
        }

        val finished = process.waitFor(timeoutSeconds, TimeUnit.SECONDS)
        if (!finished) {
            process.destroyForcibly()
            reader.join(500)
            LOGGER.info("Timed out probing {}", command.joinToString(" "))
            return null
        }
        reader.join(1_000)
        return ProcessResult(
            exitCode = process.exitValue(),
            output = output.toString(Charsets.UTF_8),
        )
    }

    private data class ProcessResult(val exitCode: Int, val output: String)

    companion object {
        private val LOGGER = Logging.getLogger(LocalBazelValueSource::class.java)
        private const val VERSION_PROBE_TIMEOUT_SECONDS = 10L
        private const val SHELL_PROBE_TIMEOUT_SECONDS = 5L
    }
}

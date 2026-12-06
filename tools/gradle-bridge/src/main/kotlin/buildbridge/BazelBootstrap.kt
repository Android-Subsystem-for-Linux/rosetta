package buildbridge

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.RandomAccessFile
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.time.Duration
import java.util.Properties
import java.util.concurrent.TimeUnit
import org.gradle.api.GradleException
import org.gradle.api.initialization.Settings
import org.gradle.api.logging.Logging

/**
 * Resolves the Bazel binary matching `.bazelversion`: checks explicit overrides, probes local
 * `bazelisk` or version-matched `bazel`, and automatically downloads & SHA-256-verifies the
 * official release binary into Gradle's user home cache if absent.
 */
internal object BazelBootstrap {
    private val logger = Logging.getLogger(BazelBootstrap::class.java)
    private val sha256Regex = Regex("^[0-9a-f]{64}$")
    private const val RELEASES_BASE_URL = "https://github.com/bazelbuild/bazel/releases/download"
    private const val VERSION_PROBE_TIMEOUT_SECONDS = 10L
    private const val SHELL_PROBE_TIMEOUT_SECONDS = 5L

    fun resolve(settings: Settings, workspaceDir: File): File {
        val expectedVersion = readBazelVersion(workspaceDir)
        val localProps = loadLocalProperties(workspaceDir)
        val explicit = resolveOption(settings, localProps, "bazel.bin", "BAZEL_BIN")
        if (!explicit.isNullOrBlank()) {
            val file = File(explicit)
            if (!file.isFile || !file.canExecute()) {
                throw GradleException("Configured bazel.bin is not executable: $explicit")
            }
            return file
        }

        val mode = resolveOption(
            settings,
            localProps,
            "bazel.toolchain.mode",
            "BAZEL_TOOLCHAIN_MODE",
        )?.lowercase() ?: "auto"
        val platform = HostPlatform.current()

        if (mode != "download") {
            val local = discoverLocalBazel(workspaceDir, platform, expectedVersion)
            if (local != null) return local
            if (mode == "local") {
                throw GradleException(
                    "bazel.toolchain.mode=local but no bazelisk or bazel $expectedVersion " +
                        "was found on PATH or standard install directories.",
                )
            }
        }

        return downloadManagedBazel(settings.gradle.gradleUserHomeDir, platform, expectedVersion)
    }

    fun buildEnv(workspaceDir: File, ndkVersion: String): Map<String, String> {
        val env = LinkedHashMap<String, String>(System.getenv())
        val sdkDir = resolveAndroidSdk(workspaceDir)
        if (sdkDir != null) {
            env.putIfAbsent("ANDROID_HOME", sdkDir.absolutePath)
            val ndkDir = File(sdkDir, "ndk/$ndkVersion")
            if (ndkDir.isDirectory) {
                env.putIfAbsent("ANDROID_NDK_HOME", ndkDir.absolutePath)
                val pyBin = File(ndkDir, "prebuilt/${HostPlatform.current().ndkHostTag}/bin")
                if (pyBin.isDirectory) {
                    val currentPath = env["PATH"].orEmpty()
                    env["PATH"] = if (currentPath.isEmpty()) {
                        pyBin.absolutePath
                    } else {
                        "${pyBin.absolutePath}${File.pathSeparator}$currentPath"
                    }
                }
            }
        }
        return env
    }

    fun resolveAndroidSdk(workspaceDir: File): File? {
        val localProps = loadLocalProperties(workspaceDir)
        val candidates = listOfNotNull(
            System.getenv("ANDROID_HOME")?.takeIf { it.isNotBlank() },
            System.getenv("ANDROID_SDK_ROOT")?.takeIf { it.isNotBlank() },
            localProps.getProperty("sdk.dir")?.takeIf { it.isNotBlank() },
            defaultSdkPath(),
        )
        return candidates.map(::File).firstOrNull { it.isDirectory }
    }

    private fun defaultSdkPath(): String? {
        val home = System.getProperty("user.home").orEmpty()
        if (home.isEmpty()) return null
        return when (HostPlatform.current().os) {
            HostPlatform.Os.MACOS -> "$home/Library/Android/sdk"
            HostPlatform.Os.LINUX -> "$home/Android/Sdk"
            HostPlatform.Os.WINDOWS -> "$home\\AppData\\Local\\Android\\Sdk"
        }
    }

    private fun readBazelVersion(workspaceDir: File): String {
        val file = File(workspaceDir, ".bazelversion")
        if (!file.isFile) {
            throw GradleException("Missing .bazelversion at ${file.absolutePath}")
        }
        return file.readLines(Charsets.UTF_8)
            .map { it.trim() }
            .firstOrNull { it.isNotEmpty() && !it.startsWith("#") }
            ?: throw GradleException("Empty .bazelversion at ${file.absolutePath}")
    }

    private fun loadLocalProperties(workspaceDir: File): Properties {
        val props = Properties()
        val file = File(workspaceDir, "local.properties")
        if (file.isFile) {
            file.inputStream().use(props::load)
        }
        return props
    }

    private fun resolveOption(
        settings: Settings,
        localProps: Properties,
        propKey: String,
        envKey: String,
    ): String? {
        val startParam = settings.gradle.startParameter.projectProperties[propKey]
        if (!startParam.isNullOrBlank()) return startParam.trim()
        val envVal = System.getenv(envKey)
        if (!envVal.isNullOrBlank()) return envVal.trim()
        return localProps.getProperty(propKey)?.trim()?.takeIf { it.isNotEmpty() }
    }

    private fun discoverLocalBazel(
        workspaceDir: File,
        platform: HostPlatform,
        expectedVersion: String,
    ): File? {
        val seen = mutableSetOf<File>()
        val candidates = mutableListOf<File>()
        for (dir in searchDirectories(platform)) {
            for (name in candidateNames(platform)) {
                candidates.add(File(dir, name))
            }
        }
        if (!platform.isWindows) {
            candidates.addAll(discoverFromLoginShell(workspaceDir))
        }
        for (candidate in candidates) {
            if (!candidate.isFile || !candidate.canExecute()) continue
            val real = runCatching { candidate.toPath().toRealPath().toFile() }
                .getOrElse { candidate.absoluteFile }
            if (!seen.add(real)) continue
            if (isBazelisk(candidate, real)) return candidate
            if (matchesBazelVersion(candidate, platform, expectedVersion, workspaceDir)) {
                return candidate
            }
        }
        return null
    }

    private fun isBazelisk(candidate: File, real: File): Boolean =
        candidate.name.lowercase().startsWith("bazelisk") ||
            real.name.lowercase().startsWith("bazelisk")

    private fun matchesBazelVersion(
        candidate: File,
        platform: HostPlatform,
        expectedVersion: String,
        workspaceDir: File,
    ): Boolean {
        val cmd = if (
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
        val output = runCapture(cmd, workspaceDir, VERSION_PROBE_TIMEOUT_SECONDS) ?: return false
        val pattern = Regex("^bazel\\s+${Regex.escape(expectedVersion)}(\\s|$)")
        return output.lineSequence().map { it.trim() }.any { pattern.containsMatchIn(it) }
    }

    private fun searchDirectories(platform: HostPlatform): List<File> {
        val raw = mutableListOf<String>()
        System.getenv("PATH").orEmpty()
            .split(File.pathSeparator)
            .map { it.trim() }
            .filter { it.isNotEmpty() }
            .forEach(raw::add)
        val home = System.getProperty("user.home").orEmpty()
        when (platform.os) {
            HostPlatform.Os.MACOS -> {
                raw.addAll(listOf("/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"))
                if (home.isNotEmpty()) raw.addAll(listOf("$home/.local/bin", "$home/bin"))
            }

            HostPlatform.Os.LINUX -> {
                raw.addAll(listOf("/usr/local/bin", "/usr/bin", "/snap/bin"))
                if (home.isNotEmpty()) {
                    raw.addAll(listOf("$home/.local/bin", "$home/bin", "$home/.nix-profile/bin"))
                }
            }

            HostPlatform.Os.WINDOWS -> {
                System.getenv("LOCALAPPDATA")?.takeIf { it.isNotBlank() }
                    ?.let { raw.add("$it\\Microsoft\\WinGet\\Links") }
                System.getenv("ProgramData")?.takeIf { it.isNotBlank() }
                    ?.let { raw.add("$it\\chocolatey\\bin") }
                if (home.isNotEmpty()) {
                    raw.addAll(listOf("$home\\scoop\\shims", "$home\\.local\\bin"))
                }
            }
        }
        return raw.map(::File).distinctBy { it.absolutePath }.filter { it.isDirectory }
    }

    private fun candidateNames(platform: HostPlatform): List<String> = if (platform.isWindows) {
        listOf("bazelisk.exe", "bazelisk.cmd", "bazelisk.bat", "bazel.exe", "bazel.cmd")
    } else {
        listOf("bazelisk", "bazel")
    }

    private fun discoverFromLoginShell(workspaceDir: File): List<File> {
        val preferred = System.getenv("SHELL")?.trim()?.takeIf { path ->
            val name = File(path).name
            (name == "zsh" || name == "bash" || name == "sh") && File(path).canExecute()
        }
        val shell = listOfNotNull(preferred, "/bin/zsh", "/bin/bash", "/bin/sh")
            .distinct()
            .firstOrNull { File(it).canExecute() }
            ?: return emptyList()
        val out = runCapture(
            listOf(shell, "-lc", "command -v bazelisk 2>/dev/null; command -v bazel 2>/dev/null"),
            workspaceDir,
            SHELL_PROBE_TIMEOUT_SECONDS,
        ) ?: return emptyList()
        return out.lineSequence()
            .map { it.trim() }
            .filter { it.startsWith("/") }
            .distinct()
            .map(::File)
            .toList()
    }

    private fun downloadManagedBazel(
        gradleUserHome: File,
        platform: HostPlatform,
        version: String,
    ): File {
        val cacheDir = File(gradleUserHome, "bazel-toolchains/$version/${platform.classifier}")
        cacheDir.mkdirs()
        val target = File(cacheDir, platform.executableName)
        val lockFile = File(cacheDir, "download.lock")

        RandomAccessFile(lockFile, "rw").use { raf ->
            raf.channel.lock().use {
                if (target.isFile && target.canExecute()) return target
                val assetName = platform.releaseAssetName(version)
                val shaName = platform.checksumAssetName(version)
                val baseUrl = "$RELEASES_BASE_URL/$version"
                logger.lifecycle("Downloading Bazel $version ($assetName) into ${cacheDir.path}...")

                val client = HttpClient.newBuilder()
                    .followRedirects(HttpClient.Redirect.NORMAL)
                    .connectTimeout(Duration.ofSeconds(30))
                    .build()

                val expectedSha = parseChecksum(
                    downloadText(client, "$baseUrl/$shaName"),
                    assetName,
                )
                val tmp = File(cacheDir, "${platform.executableName}.tmp")
                downloadFile(client, "$baseUrl/$assetName", tmp)
                val actualSha = sha256(tmp)
                if (actualSha != expectedSha) {
                    tmp.delete()
                    throw GradleException(
                        "Bazel SHA-256 mismatch for $assetName: " +
                            "expected $expectedSha, got $actualSha",
                    )
                }
                Files.move(
                    tmp.toPath(),
                    target.toPath(),
                    StandardCopyOption.REPLACE_EXISTING,
                    StandardCopyOption.ATOMIC_MOVE,
                )
                if (!target.setExecutable(true, false)) {
                    throw GradleException("Failed to mark downloaded Bazel executable: $target")
                }
                return target
            }
        }
    }

    private fun downloadText(client: HttpClient, url: String): String {
        val req = HttpRequest.newBuilder(URI.create(url))
            .timeout(Duration.ofSeconds(60))
            .GET()
            .build()
        val resp = client.send(req, HttpResponse.BodyHandlers.ofString(Charsets.UTF_8))
        if (resp.statusCode() !in 200..299) {
            throw GradleException("Failed to download $url (HTTP ${resp.statusCode()})")
        }
        return resp.body()
    }

    private fun downloadFile(client: HttpClient, url: String, dest: File) {
        val req = HttpRequest.newBuilder(URI.create(url))
            .timeout(Duration.ofMinutes(10))
            .GET()
            .build()
        val resp = client.send(req, HttpResponse.BodyHandlers.ofFile(dest.toPath()))
        if (resp.statusCode() !in 200..299) {
            dest.delete()
            throw GradleException("Failed to download $url (HTTP ${resp.statusCode()})")
        }
    }

    private fun parseChecksum(content: String, expectedAsset: String): String {
        val line = content.lineSequence().map { it.trim() }.firstOrNull { it.isNotEmpty() }
            ?: throw GradleException("Empty SHA-256 checksum for $expectedAsset")
        val tokens = line.split(Regex("\\s+"))
        val digest = tokens[0].lowercase()
        if (!sha256Regex.matches(digest)) {
            throw GradleException("Invalid SHA-256 digest '$digest' for $expectedAsset")
        }
        if (tokens.size >= 2) {
            val listed = tokens[1].removePrefix("*")
            if (listed != expectedAsset) {
                throw GradleException(
                    "Checksum asset mismatch: expected '$expectedAsset', found '$listed'",
                )
            }
        }
        return digest
    }

    private fun sha256(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buf = ByteArray(64 * 1024)
        file.inputStream().use { input ->
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                digest.update(buf, 0, n)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private fun runCapture(cmd: List<String>, dir: File, timeoutSeconds: Long): String? {
        val proc = runCatching {
            ProcessBuilder(cmd).directory(dir).redirectErrorStream(true).start()
        }.getOrNull() ?: return null
        val out = ByteArrayOutputStream()
        val reader = Thread { runCatching { proc.inputStream.copyTo(out) } }.apply {
            isDaemon = true
            start()
        }
        if (!proc.waitFor(timeoutSeconds, TimeUnit.SECONDS)) {
            proc.destroyForcibly()
            reader.join(500)
            return null
        }
        reader.join(1_000)
        return if (proc.exitValue() == 0) out.toString(Charsets.UTF_8) else null
    }
}

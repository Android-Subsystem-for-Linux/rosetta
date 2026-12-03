package com.github.rosetta.gradle

import java.io.File
import java.io.InputStream
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.nio.file.StandardCopyOption
import java.nio.file.StandardOpenOption
import java.security.MessageDigest
import java.time.Duration
import java.util.Locale
import java.util.zip.GZIPInputStream
import org.apache.commons.compress.archivers.tar.TarArchiveInputStream
import org.apache.commons.compress.archivers.zip.ZipFile
import org.apache.commons.compress.compressors.xz.XZCompressorInputStream
import org.gradle.api.GradleException

/**
 * Downloads, SHA-256 verifies and atomically unpacks pinned official toolchain archives under
 * `${GRADLE_USER_HOME}/caches/rosetta-toolchains/` when the host lacks a qualifying local binary.
 */
internal object ToolArchive {
    const val ZIG_VERSION = "0.16.0"
    const val NODE_VERSION = "26.14.0"
    const val NODE_MIN_MAJOR = 26
    const val GO_VERSION = "1.27.4"
    const val BAZEL_VERSION = "8.4.2"

    data class Host(val os: String, val arch: String) {
        val isWindows: Boolean get() = os == "windows"
    }

    data class Spec(
        val name: String,
        val version: String,
        val url: String,
        val sha256: String,
        val executable: String,
        val rawBinary: Boolean = false,
    )

    fun currentHost(): Host {
        val rawOs = System.getProperty("os.name").lowercase(Locale.ROOT)
        val os = when {
            rawOs.contains("mac") -> "macos"
            rawOs.contains("windows") -> "windows"
            rawOs.contains("linux") -> "linux"
            else -> throw GradleException("不支持的构建宿主操作系统：$rawOs")
        }
        val rawArch = System.getProperty("os.arch").lowercase(Locale.ROOT)
        val arch = when (rawArch) {
            "aarch64", "arm64" -> "aarch64"
            "x86_64", "amd64" -> "x86_64"
            else -> throw GradleException("不支持的构建宿主架构：$rawArch")
        }
        return Host(os, arch)
    }

    fun vcpkgHostTriplet(host: Host = currentHost()): String {
        val arch = if (host.arch == "aarch64") "arm64" else "x64"
        val os = if (host.os == "macos") "osx" else host.os
        return "$arch-$os"
    }

    fun zig(host: Host = currentHost()): Spec {
        val key = "${host.arch}-${host.os}"
        val (ext, sha) = ZIG_ARTIFACTS[key]
            ?: throw GradleException("缺少 Zig $ZIG_VERSION 平台映射：$key")
        val exe = if (host.isWindows) "zig.exe" else "zig"
        return Spec(
            name = "zig",
            version = ZIG_VERSION,
            url = "https://ziglang.org/download/$ZIG_VERSION/zig-$key-$ZIG_VERSION.$ext",
            sha256 = sha,
            executable = exe,
        )
    }

    fun node(host: Host = currentHost()): Spec {
        val platform = when (host) {
            Host("macos", "aarch64") -> "darwin-arm64"
            Host("macos", "x86_64") -> "darwin-x64"
            Host("linux", "x86_64") -> "linux-x64"
            Host("linux", "aarch64") -> "linux-arm64"
            Host("windows", "x86_64") -> "win-x64"
            Host("windows", "aarch64") -> "win-arm64"
            else -> throw GradleException("缺少 Node.js $NODE_VERSION 平台映射：$host")
        }
        val (ext, sha) = NODE_ARTIFACTS[platform]
            ?: throw GradleException("缺少 Node.js $NODE_VERSION 校验值：$platform")
        val exe = if (host.isWindows) "node.exe" else "bin/node"
        return Spec(
            name = "node",
            version = NODE_VERSION,
            url = "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-$platform.$ext",
            sha256 = sha,
            executable = exe,
        )
    }

    fun go(host: Host = currentHost()): Spec {
        val platform = when (host) {
            Host("macos", "aarch64") -> "darwin-arm64"
            Host("macos", "x86_64") -> "darwin-amd64"
            Host("linux", "x86_64") -> "linux-amd64"
            Host("linux", "aarch64") -> "linux-arm64"
            Host("windows", "x86_64") -> "windows-amd64"
            Host("windows", "aarch64") -> "windows-arm64"
            else -> throw GradleException("缺少 Go $GO_VERSION 平台映射：$host")
        }
        val (ext, sha) = GO_ARTIFACTS[platform]
            ?: throw GradleException("缺少 Go $GO_VERSION 校验值：$platform")
        val exe = if (host.isWindows) "bin/go.exe" else "bin/go"
        return Spec(
            name = "go",
            version = GO_VERSION,
            url = "https://go.dev/dl/go$GO_VERSION.$platform.$ext",
            sha256 = sha,
            executable = exe,
        )
    }

    fun bazel(host: Host = currentHost()): Spec {
        val (platform, ext) = when (host) {
            Host("macos", "aarch64") -> "darwin-arm64" to ""
            Host("macos", "x86_64") -> "darwin-x86_64" to ""
            Host("linux", "x86_64") -> "linux-x86_64" to ""
            Host("linux", "aarch64") -> "linux-arm64" to ""
            Host("windows", "x86_64") -> "windows-x86_64" to ".exe"
            Host("windows", "aarch64") -> "windows-arm64" to ".exe"
            else -> throw GradleException("缺少 Bazel $BAZEL_VERSION 平台映射：$host")
        }
        val sha = BAZEL_ARTIFACTS[platform]
            ?: throw GradleException("缺少 Bazel $BAZEL_VERSION 校验值：$platform")
        val exe = if (host.isWindows) "bazel.exe" else "bazel"
        return Spec(
            name = "bazel",
            version = BAZEL_VERSION,
            url = "https://github.com/bazelbuild/bazel/releases/download/" +
                "$BAZEL_VERSION/bazel-$BAZEL_VERSION-$platform$ext",
            sha256 = sha,
            executable = exe,
            rawBinary = true,
        )
    }

    /** Ensures [spec] is unpacked under [cacheRoot] and returns the absolute executable path. */
    fun provision(cacheRoot: File, spec: Spec): File {
        cacheRoot.mkdirs()
        val key = "${spec.name}-${spec.version}-${spec.sha256.take(12)}"
        val targetDir = File(cacheRoot, key)
        val binary = targetDir.resolve(spec.executable)
        if (binary.isFile && binary.canExecute()) return binary

        val lockFile = File(cacheRoot, "$key.lock")
        FileChannel.open(
            lockFile.toPath(),
            StandardOpenOption.CREATE,
            StandardOpenOption.WRITE,
        ).use { channel ->
            channel.lock().use {
                if (binary.isFile && binary.canExecute()) return binary
                val archiveName = spec.url.substringAfterLast('/')
                val archive = File(cacheRoot, "downloads/$archiveName")
                downloadVerified(spec.url, spec.sha256, archive)
                val staging = File(cacheRoot, "$key.staging")
                staging.deleteRecursively()
                staging.mkdirs()
                try {
                    if (spec.rawBinary) {
                        val staged = staging.resolve(spec.executable)
                        staged.parentFile.mkdirs()
                        moveReplacing(archive.toPath(), staged.toPath())
                        staged.setExecutable(true, false)
                    } else {
                        extractStripped(archive, staging)
                        archive.delete()
                    }
                    targetDir.deleteRecursively()
                    moveReplacing(staging.toPath(), targetDir.toPath())
                } finally {
                    staging.deleteRecursively()
                }
            }
        }
        if (!binary.isFile || !binary.canExecute()) {
            throw GradleException("${spec.name} ${spec.version} 解压后缺少可执行文件：$binary")
        }
        return binary
    }

    private fun downloadVerified(url: String, expectedSha256: String, target: File) {
        if (target.isFile && sha256Of(target) == expectedSha256) return
        target.parentFile.mkdirs()
        val partial = File(target.parentFile, "${target.name}.part")
        val client = HttpClient.newBuilder()
            .followRedirects(HttpClient.Redirect.NORMAL)
            .connectTimeout(Duration.ofSeconds(30))
            .build()
        var lastError: Throwable? = null
        for (attempt in 1..3) {
            try {
                val request = HttpRequest.newBuilder(URI.create(url))
                    .header("User-Agent", "rosetta-gradle-toolchain")
                    .timeout(Duration.ofMinutes(10))
                    .GET()
                    .build()
                val response = client.send(
                    request,
                    HttpResponse.BodyHandlers.ofFile(partial.toPath()),
                )
                if (response.statusCode() !in 200..299) {
                    throw GradleException("下载 $url 失败：HTTP ${response.statusCode()}")
                }
                val actual = sha256Of(partial)
                if (actual != expectedSha256) {
                    partial.delete()
                    throw GradleException("$url 的 SHA-256 为 $actual，期望 $expectedSha256")
                }
                moveReplacing(partial.toPath(), target.toPath())
                return
            } catch (error: Exception) {
                partial.delete()
                lastError = error
                if (attempt == 3) break
                Thread.sleep(attempt * 1000L)
            }
        }
        throw GradleException("自动获取工具链失败（$url）：${lastError?.message}", lastError)
    }

    private fun extractStripped(archive: File, destination: File) {
        val name = archive.name.lowercase(Locale.ROOT)
        when {
            name.endsWith(".tar.xz") -> archive.inputStream().buffered().use { raw ->
                XZCompressorInputStream(raw).use { xz -> extractTar(xz, destination) }
            }

            name.endsWith(".tar.gz") || name.endsWith(".tgz") -> archive.inputStream().buffered()
                .use { raw ->
                    GZIPInputStream(raw).use { gz -> extractTar(gz, destination) }
                }

            name.endsWith(".zip") -> extractZip(archive, destination)

            else -> throw GradleException("不支持的工具链归档格式：${archive.name}")
        }
    }

    private fun extractTar(stream: InputStream, destination: File) {
        val rootPath = destination.canonicalFile.toPath()
        TarArchiveInputStream(stream).use { tar ->
            while (true) {
                val entry = tar.nextEntry ?: break
                val stripped = entry.name.removePrefix("./").substringAfter('/', "")
                if (stripped.isEmpty()) continue
                val target = resolveWithin(rootPath, stripped)
                when {
                    entry.isDirectory -> Files.createDirectories(target)

                    entry.isSymbolicLink -> {
                        Files.createDirectories(target.parent)
                        Files.deleteIfExists(target)
                        Files.createSymbolicLink(target, Paths.get(entry.linkName))
                    }

                    entry.isFile -> {
                        Files.createDirectories(target.parent)
                        target.toFile().outputStream().use { tar.copyTo(it) }
                        target.toFile().setExecutable((entry.mode and 0b001_001_001) != 0, false)
                    }
                }
            }
        }
    }

    private fun extractZip(archive: File, destination: File) {
        val rootPath = destination.canonicalFile.toPath()
        ZipFile.builder().setFile(archive).get().use { zip ->
            val entries = zip.entries
            while (entries.hasMoreElements()) {
                val entry = entries.nextElement()
                val stripped = entry.name.substringAfter('/', "")
                if (stripped.isEmpty()) continue
                val target = resolveWithin(rootPath, stripped)
                if (entry.isDirectory) {
                    Files.createDirectories(target)
                    continue
                }
                Files.createDirectories(target.parent)
                if (entry.isUnixSymlink) {
                    Files.deleteIfExists(target)
                    Files.createSymbolicLink(target, Paths.get(zip.getUnixSymlink(entry)))
                    continue
                }
                zip.getInputStream(entry).use { input ->
                    Files.copy(input, target, StandardCopyOption.REPLACE_EXISTING)
                }
                if ((entry.unixMode and 0b001_001_001) != 0) {
                    target.toFile().setExecutable(true, false)
                }
            }
        }
    }

    private fun resolveWithin(root: Path, relative: String): Path {
        val resolved = root.resolve(relative).normalize()
        if (!resolved.startsWith(root)) {
            throw GradleException("工具链归档包含非法路径：$relative")
        }
        return resolved
    }

    private fun moveReplacing(source: Path, target: Path) {
        try {
            Files.move(
                source,
                target,
                StandardCopyOption.REPLACE_EXISTING,
                StandardCopyOption.ATOMIC_MOVE,
            )
        } catch (_: Exception) {
            Files.move(source, target, StandardCopyOption.REPLACE_EXISTING)
        }
    }

    private fun sha256Of(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(64 * 1024)
        file.inputStream().use { input ->
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                digest.update(buffer, 0, read)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private val ZIG_ARTIFACTS = mapOf(
        "aarch64-macos" to (
            "tar.xz" to "b23d70deaa879b5c2d486ed3316f7eaa53e84acf6fc9cc747de152450d401489"
            ),
        "x86_64-macos" to (
            "tar.xz" to "0387557ed1877bc6a2e1802c8391953baddba76081876301c522f52977b52ba7"
            ),
        "x86_64-linux" to (
            "tar.xz" to "70e49664a74374b48b51e6f3fdfbf437f6395d42509050588bd49abe52ba3d00"
            ),
        "aarch64-linux" to (
            "tar.xz" to "ea4b09bfb22ec6f6c6ceac57ab63efb6b46e17ab08d21f69f3a48b38e1534f17"
            ),
        "x86_64-windows" to (
            "zip" to "68659eb5f1e4eb1437a722f1dd889c5a322c9954607f5edcf337bc3684a75a7e"
            ),
        "aarch64-windows" to (
            "zip" to "aee38316ee4111717900f45dd3130145c39289e105541d737eb8c5ed653c78ef"
            ),
    )

    private val NODE_ARTIFACTS = mapOf(
        "darwin-arm64" to (
            "tar.xz" to "57b68150e469154b550b3c7cc37311c53daeeb8517641d601e40c53e4c8ce26a"
            ),
        "darwin-x64" to (
            "tar.xz" to "01aaf60d9c3b1c31f455775aa9d5412505b1de6298e50ce1d5d9adb3f2076b1a"
            ),
        "linux-x64" to (
            "tar.xz" to "9d71dc178e15eb59247e7acfc863b1ad501d0c8feffbec81ff775d43cfb0e8f1"
            ),
        "linux-arm64" to (
            "tar.xz" to "99064162db575e6a4cf77a6c34ea278b41d535808078766ec6ebd833915e872b"
            ),
        "win-x64" to (
            "zip" to "3a86e25cddbf8d669289f1130c59ba6b0d4a0f4726a5a1d85f26ea50806920c"
            ),
        "win-arm64" to (
            "zip" to "0ac064b041fe012ca8f95ee97f021f1d9538bb01b891d069a26a1874d1a17c20"
            ),
    )

    private val GO_ARTIFACTS = mapOf(
        "darwin-arm64" to (
            "tar.gz" to "91a44a2b8a716600ad94a4f143e156116620db8828086a6e3602291be9bd0bb4"
            ),
        "darwin-amd64" to (
            "tar.gz" to "2b799377704ef12db39bd254995d5c348c9cc8d86562ca817724390e56c38f43"
            ),
        "linux-amd64" to (
            "tar.gz" to "7226736c2339719cda28fbf3a54d71aa63bcefe376e98cef00034268dab24840"
            ),
        "linux-arm64" to (
            "tar.gz" to "3392582988a273a87ab5043ee1b2c9c17a2c3c00580bf9326c47a2e0aaaeac92"
            ),
        "windows-amd64" to (
            "zip" to "178ab98950ac69ab25069307dc6ade79f3816e414cce95b4da166a115cde1e7e"
            ),
        "windows-arm64" to (
            "zip" to "9e7a72565792b8ab370b37ac9ac109799237abacb39ff2f541c438b963c0cc64"
            ),
    )

    private val BAZEL_ARTIFACTS = mapOf(
        "darwin-arm64" to "45e9388abf21d1107e146ea366ad080eb93cb6a5f3a4a3b048f78de0bc3faffa",
        "darwin-x86_64" to "ce73346274c379f77880db8bd8b9c8569885fe56f19386173760949da9078df0",
        "linux-x86_64" to "4dc8e99dfa802e252dac176d08201fd15c542ae78c448c8a89974b6f387c282c",
        "linux-arm64" to "58e6042fc54f3bf5704452b579f575ae935817d4b842a76123f05fae6b1f9a83",
        "windows-x86_64" to "17d2a181c8d9054495095456ba53e8dc36b9e35daa30b462d22bb959475fd9cc",
        "windows-arm64" to "2b33daaf3eafea82d1497a9188224054783e06dd71e91c5ad8d4d1e0d73de0ed",
    )
}

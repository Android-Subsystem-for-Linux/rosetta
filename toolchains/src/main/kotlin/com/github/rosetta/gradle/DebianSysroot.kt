package com.github.rosetta.gradle

import java.io.File
import java.io.InputStream
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.zip.GZIPInputStream
import org.apache.commons.compress.archivers.ar.ArArchiveInputStream
import org.apache.commons.compress.archivers.tar.TarArchiveInputStream
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.tukaani.xz.XZInputStream

/**
 * Verifies pinned Debian ARM64 `.deb` packages by SHA-256 and extracts a self-contained,
 * usrmerged cross-compilation sysroot with relative symlinks (no host `dpkg` required).
 */
abstract class DebianSysroot : PayloadTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val packages: ConfigurableFileCollection

    /** Package file name to its pinned SHA-256. */
    @get:Input
    abstract val sha256: MapProperty<String, String>

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @TaskAction
    fun assemble() {
        val output = outputDirectory.get().asFile
        output.deleteRecursively()
        output.mkdirs()
        val root = output.canonicalFile.toPath()
        prepareUsrMerge(root)

        val expected = sha256.get()
        val files = packages.files.sortedBy { it.name }
        val seen = HashSet<String>()
        for (deb in files) {
            val want = expected[deb.name] ?: throw GradleException("未固定 SHA-256 的包: ${deb.name}")
            val actual = digest(deb)
            if (actual != want) {
                throw GradleException("${deb.name} 的 SHA-256 为 $actual，期望 $want")
            }
            extractDeb(deb, root)
            seen += deb.name
        }
        val missing = expected.keys - seen
        if (missing.isNotEmpty()) {
            throw GradleException("缺少已声明的 Debian sysroot 包: $missing")
        }
    }

    private fun prepareUsrMerge(root: Path) {
        for (dir in listOf("usr/lib", "usr/include", "usr/bin", "usr/sbin")) {
            Files.createDirectories(root.resolve(dir))
        }
        for (top in listOf("lib", "bin", "sbin")) {
            Files.createSymbolicLink(root.resolve(top), Paths.get("usr/$top"))
        }
    }

    private fun extractDeb(deb: File, root: Path) {
        var foundData = false
        ArArchiveInputStream(deb.inputStream().buffered()).use { ar ->
            while (true) {
                val entry = ar.nextEntry ?: break
                val stream: InputStream = when (entry.name) {
                    "data.tar.xz" -> XZInputStream(ar)
                    "data.tar.gz" -> GZIPInputStream(ar)
                    "data.tar" -> ar
                    else -> continue
                }
                foundData = true
                extractTar(TarArchiveInputStream(stream), root, deb.name)
                break
            }
        }
        if (!foundData) {
            throw GradleException("${deb.name} 缺少支持的 data.tar 载荷")
        }
    }

    private fun extractTar(tar: TarArchiveInputStream, root: Path, packageName: String) {
        while (true) {
            val entry = tar.nextEntry ?: break
            val rel = normalizeUsrMerge(entry.name) ?: continue
            if (!shouldExtract(rel)) continue
            val target = resolveWithin(root, rel, packageName)
            when {
                entry.isDirectory -> Files.createDirectories(target)

                entry.isSymbolicLink -> createSymlink(root, target, entry.linkName, packageName)

                entry.isLink -> {
                    val linked = normalizeUsrMerge(entry.linkName) ?: continue
                    val src = resolveWithin(root, linked, packageName)
                    Files.createDirectories(target.parent)
                    Files.deleteIfExists(target)
                    Files.createLink(target, src)
                }

                entry.isFile -> {
                    Files.createDirectories(target.parent)
                    Files.deleteIfExists(target)
                    target.toFile().outputStream().use { tar.copyTo(it) }
                    target.toFile().setExecutable((entry.mode and 0b001_001_001) != 0, false)
                }
            }
        }
    }

    private fun createSymlink(root: Path, target: Path, rawLink: String, packageName: String) {
        Files.createDirectories(target.parent)
        Files.deleteIfExists(target)
        val linkTarget = if (rawLink.startsWith("/")) {
            val normalized = normalizeUsrMerge(rawLink) ?: "usr"
            val dest = resolveWithin(root, normalized, packageName)
            target.parent.relativize(dest)
        } else {
            Paths.get(rawLink)
        }
        Files.createSymbolicLink(target, linkTarget)
    }

    private fun normalizeUsrMerge(raw: String): String? {
        val cleaned = raw.removePrefix("./").removePrefix("/").trimEnd('/')
        if (cleaned.isEmpty() || cleaned == ".") return null
        return when {
            cleaned == "lib" -> "usr/lib"
            cleaned.startsWith("lib/") -> "usr/$cleaned"
            cleaned == "bin" -> "usr/bin"
            cleaned.startsWith("bin/") -> "usr/$cleaned"
            cleaned == "sbin" -> "usr/sbin"
            cleaned.startsWith("sbin/") -> "usr/$cleaned"
            else -> cleaned
        }
    }

    private fun shouldExtract(rel: String): Boolean = rel == "usr" ||
        rel == "usr/include" ||
        rel.startsWith("usr/include/") ||
        rel == "usr/lib" ||
        rel.startsWith("usr/lib/") ||
        rel == "usr/share" ||
        rel == "usr/share/pkgconfig" ||
        rel.startsWith("usr/share/pkgconfig/") ||
        rel == "usr/share/doc" ||
        (
            rel.startsWith("usr/share/doc/") &&
                (rel.endsWith("/copyright") || !rel.drop(14).contains('/'))
            )

    private fun resolveWithin(root: Path, relative: String, packageName: String): Path {
        val resolved = root.resolve(relative).normalize()
        if (!resolved.startsWith(root)) {
            throw GradleException("$packageName 包含越界路径：$relative")
        }
        return resolved
    }
}

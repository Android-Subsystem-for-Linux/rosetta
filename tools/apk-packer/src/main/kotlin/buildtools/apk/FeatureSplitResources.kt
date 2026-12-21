package buildtools.apk

import buildtools.common.BridgeSupport
import java.io.BufferedOutputStream
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.TreeMap
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream
import javax.tools.ToolProvider

/** Compiles, links, and packages feature-owned Android resources and generated `R.class` JARs. */
internal object FeatureSplitResources {
    fun parsePackageId(raw: String): Int {
        val trimmed = raw.trim()
        val parsed = if (trimmed.startsWith("0x", ignoreCase = true)) {
            trimmed.substring(2).toIntOrNull(16)
        } else {
            trimmed.toIntOrNull(10)
        }
        require(parsed != null && parsed in 0x80..0xfe) {
            "Invalid --resource-package-id '$raw': must be in 0x80..0xfe for feature splits"
        }
        return parsed
    }

    fun compile(aapt2Bin: Path, resourceFiles: Map<String, Path>, workDir: Path): Path {
        val resDir = workDir.resolve("res")
        for ((rel, src) in resourceFiles) {
            val clean = rel.trimStart('/')
            require(clean.isNotEmpty() && !clean.contains("..")) {
                "Invalid --resource-file path '$rel'"
            }
            val dest = resDir.resolve(clean)
            Files.createDirectories(dest.parent)
            Files.copy(src, dest)
        }
        val compiledZip = workDir.resolve("compiled-res.zip")
        BridgeSupport.runProcessChecked(
            "aapt2 compile feature resources",
            aapt2Bin.toAbsolutePath().toString(),
            "compile",
            "--dir",
            resDir.toAbsolutePath().toString(),
            "-o",
            compiledZip.toAbsolutePath().toString(),
        )
        return compiledZip
    }

    fun link(
        aapt2Bin: Path,
        baseApk: Path,
        androidJar: Path,
        manifestXml: Path,
        minSdk: Int,
        targetSdk: Int,
        resourcePackage: String,
        resourcePackageId: Int,
        compiledResZip: Path?,
        rJavaDir: Path?,
        linkedApk: Path,
    ) {
        val cmd = mutableListOf(
            aapt2Bin.toAbsolutePath().toString(),
            "link",
            "-I",
            baseApk.toAbsolutePath().toString(),
            "-I",
            androidJar.toAbsolutePath().toString(),
            "--manifest",
            manifestXml.toAbsolutePath().toString(),
            "--min-sdk-version",
            minSdk.toString(),
            "--target-sdk-version",
            targetSdk.toString(),
            "-o",
            linkedApk.toAbsolutePath().toString(),
        )
        if (compiledResZip != null && rJavaDir != null) {
            Files.createDirectories(rJavaDir)
            cmd.addAll(
                listOf(
                    "--package-id",
                    "0x${resourcePackageId.toString(16)}",
                    "--custom-package",
                    resourcePackage,
                    "--java",
                    rJavaDir.toAbsolutePath().toString(),
                    compiledResZip.toAbsolutePath().toString(),
                ),
            )
        }
        BridgeSupport.runProcessChecked("aapt2 link feature manifest", *cmd.toTypedArray())
    }

    fun compileGeneratedRJar(splitName: String, rJavaDir: Path, workDir: Path): Path {
        val javaFiles = Files.walk(rJavaDir).use { stream ->
            stream.filter { Files.isRegularFile(it) && it.fileName.toString().endsWith(".java") }
                .sorted()
                .toList()
        }
        check(javaFiles.isNotEmpty()) {
            "aapt2 link generated no R.java for feature split '$splitName'"
        }
        val classesDir = workDir.resolve("r-classes")
        Files.createDirectories(classesDir)
        val compiler = checkNotNull(ToolProvider.getSystemJavaCompiler()) {
            "JDK JavaCompiler unavailable for feature split R.java compilation"
        }
        val args = listOf(
            "--release",
            "17",
            "-d",
            classesDir.toAbsolutePath().toString(),
        ) + javaFiles.map { it.toAbsolutePath().toString() }
        val rc = compiler.run(null, null, null, *args.toTypedArray())
        check(rc == 0) { "javac failed compiling R.java for feature split '$splitName'" }

        val rJar = workDir.resolve("r-classes.jar")
        val classFiles = Files.walk(classesDir).use { stream ->
            stream.filter { Files.isRegularFile(it) && it.fileName.toString().endsWith(".class") }
                .sorted()
                .toList()
        }
        ZipOutputStream(
            BufferedOutputStream(FileOutputStream(rJar.toFile())),
            StandardCharsets.UTF_8,
        ).use { zos ->
            for (cls in classFiles) {
                val rel = classesDir.relativize(cls).toString().replace('\\', '/')
                BridgeSupport.writeZipEntry(zos, rel, Files.readAllBytes(cls), stored = false)
            }
        }
        return rJar
    }

    fun ingestLinkedApk(
        linkedApk: Path,
        entries: TreeMap<String, ApkZipSupport.EntryData>,
        hasCompiledResources: Boolean,
    ) {
        ZipFile(linkedApk.toFile()).use { zf ->
            val hasResEntries = hasCompiledResources || zf.entries().asSequence()
                .any { !it.isDirectory && it.name.startsWith("res/") }
            val manifestEntry = requireNotNull(zf.getEntry("AndroidManifest.xml")) {
                "aapt2 link output missing AndroidManifest.xml: $linkedApk"
            }
            entries["AndroidManifest.xml"] = ApkZipSupport.EntryData(
                zf.getInputStream(manifestEntry).use { it.readAllBytes() },
                stored = false,
            )
            if (hasResEntries) {
                for (ze in zf.entries().asIterator()) {
                    if (ze.isDirectory) continue
                    if (ze.name == "resources.arsc" || ze.name.startsWith("res/")) {
                        val stored = ze.name == "resources.arsc" || ze.method == ZipEntry.STORED
                        entries[ze.name] = ApkZipSupport.EntryData(
                            zf.getInputStream(ze).use { it.readAllBytes() },
                            stored = stored,
                        )
                    }
                }
            }
        }
    }
}

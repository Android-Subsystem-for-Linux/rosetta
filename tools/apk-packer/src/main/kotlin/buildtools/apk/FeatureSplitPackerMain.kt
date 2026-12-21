package buildtools.apk

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import com.android.apksig.ApkSigner
import com.android.apksig.KeyConfig
import com.android.tools.r8.CompilationMode
import com.android.tools.r8.D8
import com.android.tools.r8.D8Command
import com.android.tools.r8.OutputMode
import java.io.BufferedOutputStream
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.TreeMap
import java.util.TreeSet
import java.util.zip.Deflater
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

/**
 * Deterministic Android dynamic feature split APK assembler enforcing:
 *  1. Hard `.class` path overlap rejection between feature JARs and base JARs
 *  2. Feature-exclusive DEX compilation via D8 against base classpath + android.jar
 *  3. SPI relocation from META-INF/services/<fqcn> into assets/<prefix>/<split>/<fqcn>
 *  4. Dynamic feature AndroidManifest.xml linked via `aapt2 link -I <base_apk>` (omitting empty resources.arsc)
 *  5. Feature-exclusive AAR JNI `.so` extraction + explicit `.so` + stored/compressed assets
 *  6. 16 KB ELF page alignment via `zipalign -P 16 -f 4` and apksig v2/v3 signing
 */
object FeatureSplitPackerMain {
    private val SPLIT_NAME_RE = Regex("^[A-Za-z][A-Za-z0-9_]*$")
    private val PKG_NAME_RE = Regex("""\bname='([^']+)'""")
    private val VERSION_CODE_RE = Regex("""\bversionCode='([^']*)'""")
    private val VERSION_NAME_RE = Regex("""\bversionName='([^']*)'""")
    private const val META_INF_SERVICES_PREFIX = "META-INF/services/"

    internal class EntryData(val bytes: ByteArray, val stored: Boolean)

    internal data class BaseApkMetadata(
        val packageName: String,
        val versionCode: String,
        val versionName: String,
    )

    internal data class ClassScanResult(
        val programJarsWithClasses: List<Path>,
        val classCount: Int,
    )

    private data class CliConfig(
        val splitName: String,
        val baseApk: Path,
        val androidJar: Path,
        val aapt2Bin: Path,
        val zipalignBin: Path,
        val keystore: Path,
        val storePass: String,
        val keyAlias: String,
        val keyPass: String,
        val minSdk: Int,
        val targetSdk: Int,
        val titleResource: String,
        val spiAssetPrefix: String,
        val release: Boolean,
        val manifestComponentsFile: Path?,
        val baseJars: List<Path>,
        val featureJars: List<Path>,
        val abiFilters: Set<String>,
        val aarNativeLibZips: List<Path>,
        val nativeLibs: Map<String, Path>,
        val storedAssets: Map<String, Path>,
        val compressedAssets: Map<String, Path>,
        val storedAssetDirs: List<Pair<String, Path>>,
        val outApk: Path,
    )

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(rawArgs)
        val scan = assertNoClassOverlap(cfg.splitName, cfg.baseJars, cfg.featureJars)
        val baseLibEntries = readBaseLibEntries(cfg.baseApk)

        val entries = TreeMap<String, EntryData>()
        val relocatedServices = collectRelocatedServices(
            cfg.featureJars,
            cfg.spiAssetPrefix,
            cfg.splitName,
        )
        for ((assetPath, content) in relocatedServices) {
            entries[assetPath] = EntryData(content, stored = false)
        }

        extractAarNativeLibs(cfg.aarNativeLibZips, cfg.abiFilters, baseLibEntries, entries)
        ingestNativeLibs(cfg.nativeLibs, baseLibEntries, entries)
        ingestAssets(cfg.storedAssets, cfg.compressedAssets, cfg.storedAssetDirs, entries)

        val workDir = Files.createTempDirectory("feature-split-packer-")
        try {
            val hasDex = if (scan.programJarsWithClasses.isNotEmpty()) {
                compileDex(cfg, scan.programJarsWithClasses, workDir, entries)
            } else {
                false
            }
            val badging = runProcessCapture(
                "aapt2 dump badging",
                workDir.resolve("badging.err"),
                cfg.aapt2Bin.toAbsolutePath().toString(),
                "dump",
                "badging",
                cfg.baseApk.toAbsolutePath().toString(),
            )
            val baseMeta = parseBaseApkMetadata(badging)
            val componentsXml = cfg.manifestComponentsFile?.let {
                Files.readString(it, StandardCharsets.UTF_8).trim()
            }.orEmpty()
            val manifestXmlPath = workDir.resolve("AndroidManifest.xml")
            val manifestContent = buildFeatureManifestXml(
                meta = baseMeta,
                splitName = cfg.splitName,
                minSdk = cfg.minSdk,
                targetSdk = cfg.targetSdk,
                titleResource = cfg.titleResource,
                hasCode = hasDex,
                componentsXml = componentsXml,
            )
            Files.writeString(manifestXmlPath, manifestContent, StandardCharsets.UTF_8)

            val linkedApk = workDir.resolve("linked.apk")
            linkManifest(cfg, manifestXmlPath, linkedApk)
            ingestLinkedManifest(linkedApk, entries)

            val unaligned = workDir.resolve("unaligned.apk")
            writeDeterministicZip(entries, unaligned)
            val aligned = workDir.resolve("aligned.apk")
            runZipAlign(cfg.zipalignBin, unaligned, aligned)
            signApk(aligned, cfg)
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private fun parseArgs(rawArgs: Array<String>): CliConfig {
        val parser = ArgParser.parse(rawArgs, switches = setOf("--release"))
        val splitName = parser.string("--split-name", "")
        require(splitName.isNotEmpty() && splitName != "base" && SPLIT_NAME_RE.matches(splitName)) {
            "Invalid --split-name '$splitName': must match ${SPLIT_NAME_RE.pattern} and not be 'base'"
        }
        val titleResource = parser.string("--title-resource", "")
        require(titleResource.isNotEmpty()) { "Missing --title-resource" }
        val spiPrefix = parser.string("--spi-asset-prefix", "services").trim('/')
        require(spiPrefix.isNotEmpty()) { "--spi-asset-prefix must not be empty" }

        val cfg = CliConfig(
            splitName = splitName,
            baseApk = parser.requirePath("--base-apk"),
            androidJar = parser.requirePath("--android-jar"),
            aapt2Bin = parser.requirePath("--aapt2"),
            zipalignBin = parser.requirePath("--zipalign"),
            keystore = parser.requirePath("--keystore"),
            storePass = parser.string("--store-pass", "android"),
            keyAlias = parser.string("--key-alias", "androiddebugkey"),
            keyPass = parser.string("--key-pass", "android"),
            minSdk = parser.int("--min-sdk", 29),
            targetSdk = parser.int("--target-sdk", 37),
            titleResource = titleResource,
            spiAssetPrefix = spiPrefix,
            release = parser.hasSwitch("--release"),
            manifestComponentsFile = parser.path("--manifest-components-file"),
            baseJars = parser.paths("--base-jar"),
            featureJars = parser.paths("--feature-jar"),
            abiFilters = parser.strings("--abi-filter").toCollection(LinkedHashSet()),
            aarNativeLibZips = parser.paths("--aar-native-libs-zip"),
            nativeLibs = parser.keyPaths("--native-lib"),
            storedAssets = parser.keyPaths("--stored-asset"),
            compressedAssets = parser.keyPaths("--compressed-asset"),
            storedAssetDirs = parser.keyPathPairs("--stored-asset-dir"),
            outApk = parser.requirePath("--out-apk"),
        )
        parser.requireAllConsumed()
        return cfg
    }

    internal fun parseBaseApkMetadata(badgingOutput: String): BaseApkMetadata {
        val pkgLine = badgingOutput.lineSequence()
            .map { it.trim() }
            .firstOrNull { it.startsWith("package:") }
        requireNotNull(pkgLine) {
            "Failed to find 'package:' line in aapt2 dump badging output:\n$badgingOutput"
        }
        val pkg = PKG_NAME_RE.find(pkgLine)?.groupValues?.get(1).orEmpty()
        require(pkg.isNotEmpty()) { "Missing package name in badging line: $pkgLine" }
        val versionCode = VERSION_CODE_RE.find(pkgLine)?.groupValues?.get(1).orEmpty()
        val versionName = VERSION_NAME_RE.find(pkgLine)?.groupValues?.get(1).orEmpty()
        return BaseApkMetadata(
            packageName = pkg,
            versionCode = versionCode,
            versionName = versionName,
        )
    }

    internal fun buildFeatureManifestXml(
        meta: BaseApkMetadata,
        splitName: String,
        minSdk: Int,
        targetSdk: Int,
        titleResource: String,
        hasCode: Boolean,
        componentsXml: String,
    ): String {
        val versionAttrs = buildString {
            if (meta.versionCode.isNotEmpty()) {
                append("\n    android:versionCode=\"")
                append(escapeXmlAttr(meta.versionCode))
                append("\"")
            }
            if (meta.versionName.isNotEmpty()) {
                append("\n    android:versionName=\"")
                append(escapeXmlAttr(meta.versionName))
                append("\"")
            }
        }
        val appBlock = if (componentsXml.isBlank()) {
            "    <application android:hasCode=\"$hasCode\" />"
        } else {
            val indented = componentsXml.lines().joinToString("\n") { line ->
                if (line.isBlank()) "" else "        $line"
            }
            "    <application android:hasCode=\"$hasCode\">\n$indented\n    </application>"
        }
        return buildString {
            appendLine("""<?xml version="1.0" encoding="utf-8"?>""")
            appendLine("""<manifest xmlns:android="http://schemas.android.com/apk/res/android"""")
            appendLine("""    xmlns:dist="http://schemas.android.com/apk/distribution"""")
            appendLine("""    package="${escapeXmlAttr(meta.packageName)}"""")
            appendLine("""    split="${escapeXmlAttr(splitName)}"""")
            append("""    android:isFeatureSplit="true"""")
            append(versionAttrs)
            appendLine(">")
            appendLine(
                """    <uses-sdk android:minSdkVersion="$minSdk" android:targetSdkVersion="$targetSdk" />""",
            )
            appendLine(
                """    <dist:module dist:instant="false" dist:title="${escapeXmlAttr(titleResource)}">""",
            )
            appendLine("""        <dist:delivery>""")
            appendLine("""            <dist:on-demand />""")
            appendLine("""        </dist:delivery>""")
            appendLine("""        <dist:fusing dist:include="true" />""")
            appendLine("""    </dist:module>""")
            appendLine(appBlock)
            appendLine("""</manifest>""")
        }
    }

    internal fun assertNoClassOverlap(
        splitName: String,
        baseJars: List<Path>,
        featureJars: List<Path>,
    ): ClassScanResult {
        val baseClasses = HashMap<String, Path>()
        for (jar in baseJars) {
            ZipFile(jar.toFile()).use { zf ->
                for (ze in zf.entries().asIterator()) {
                    if (!ze.isDirectory && isDexClassEntry(ze.name)) {
                        baseClasses.putIfAbsent(ze.name, jar)
                    }
                }
            }
        }

        val overlaps = TreeMap<String, Pair<Path, Path>>()
        val programJarsWithClasses = ArrayList<Path>()
        var totalFeatureClasses = 0
        for (jar in featureJars) {
            var jarHasClasses = false
            ZipFile(jar.toFile()).use { zf ->
                for (ze in zf.entries().asIterator()) {
                    if (!ze.isDirectory && isDexClassEntry(ze.name)) {
                        jarHasClasses = true
                        totalFeatureClasses++
                        val baseJar = baseClasses[ze.name]
                        if (baseJar != null) {
                            overlaps.putIfAbsent(ze.name, jar to baseJar)
                        }
                    }
                }
            }
            if (jarHasClasses) {
                programJarsWithClasses.add(jar)
            }
        }

        if (overlaps.isNotEmpty()) {
            val sample = overlaps.entries.take(20).joinToString("\n") { (cls, jars) ->
                "  $cls (feature=${jars.first}, base=${jars.second})"
            }
            val extra = if (overlaps.size > 20) {
                "\n  ... and ${overlaps.size - 20} more"
            } else {
                ""
            }
            error(
                "Feature split '$splitName' has ${overlaps.size} class(es) overlapping " +
                    "with base_deps:\n" + sample + extra,
            )
        }
        return ClassScanResult(
            programJarsWithClasses = programJarsWithClasses,
            classCount = totalFeatureClasses,
        )
    }

    internal fun collectRelocatedServices(
        featureJars: List<Path>,
        spiAssetPrefix: String,
        splitName: String,
    ): Map<String, ByteArray> {
        val services = TreeMap<String, TreeSet<String>>()
        for (jar in featureJars) {
            ZipFile(jar.toFile()).use { zf ->
                for (ze in zf.entries().asIterator()) {
                    val name = ze.name
                    if (!ze.isDirectory &&
                        name.startsWith(META_INF_SERVICES_PREFIX) &&
                        name.length > META_INF_SERVICES_PREFIX.length
                    ) {
                        val fqcn = name.removePrefix(META_INF_SERVICES_PREFIX)
                        val lines = services.computeIfAbsent(fqcn) { TreeSet() }
                        val data = zf.getInputStream(ze).use { it.readAllBytes() }
                        String(data, StandardCharsets.UTF_8)
                            .lineSequence()
                            .map { it.substringBefore('#').trim() }
                            .filter { it.isNotEmpty() }
                            .forEach(lines::add)
                    }
                }
            }
        }
        val normPrefix = spiAssetPrefix.trim('/')
        val out = TreeMap<String, ByteArray>()
        for ((fqcn, impls) in services) {
            if (impls.isEmpty()) continue
            val assetPath = "assets/$normPrefix/$splitName/$fqcn"
            val payload = impls
                .joinToString("\n", postfix = "\n")
                .toByteArray(StandardCharsets.UTF_8)
            out[assetPath] = payload
        }
        return out
    }

    internal fun extractAarNativeLibs(
        aarZips: List<Path>,
        abiFilters: Set<String>,
        baseLibEntries: Set<String>,
        entries: TreeMap<String, EntryData>,
    ) {
        for (zipPath in aarZips) {
            ZipFile(zipPath.toFile()).use { zf ->
                val names = zf.entries().asSequence()
                    .filter { !it.isDirectory }
                    .map { it.name }
                    .sorted()
                    .toList()
                for (name in names) {
                    val normalized = when {
                        name.startsWith("lib/") && name.endsWith(".so") -> name

                        name.startsWith("jni/") && name.endsWith(".so") ->
                            "lib/" + name.removePrefix("jni/")

                        else -> continue
                    }
                    if (abiFilters.isNotEmpty()) {
                        val abi = normalized.removePrefix("lib/").substringBefore('/')
                        if (abi !in abiFilters) continue
                    }
                    check(normalized !in baseLibEntries) {
                        "Feature AAR native library $normalized (from $zipPath) already exists in base APK"
                    }
                    val bytes = zf.getInputStream(zf.getEntry(name)).use { it.readAllBytes() }
                    val existing = entries[normalized]
                    if (existing != null) {
                        check(existing.bytes.contentEquals(bytes)) {
                            "Conflicting duplicate AAR native library $normalized from $zipPath"
                        }
                    } else {
                        entries[normalized] = EntryData(bytes, stored = true)
                    }
                }
            }
        }
    }

    private fun compileDex(
        cfg: CliConfig,
        programJars: List<Path>,
        workDir: Path,
        entries: TreeMap<String, EntryData>,
    ): Boolean {
        val dexDir = workDir.resolve("dex")
        Files.createDirectories(dexDir)
        val cmd = D8Command.builder()
            .setMinApiLevel(cfg.minSdk)
            .setMode(if (cfg.release) CompilationMode.RELEASE else CompilationMode.DEBUG)
            .addLibraryFiles(cfg.androidJar)
            .addClasspathFiles(cfg.baseJars)
            .addProgramFiles(programJars)
            .setOutput(dexDir, OutputMode.DexIndexed)
            .build()
        D8.run(cmd)

        val dexFiles = Files.list(dexDir).use { stream ->
            stream.filter { Files.isRegularFile(it) && it.fileName.toString().endsWith(".dex") }
                .sorted(compareBy { it.fileName.toString() })
                .toList()
        }
        check(dexFiles.isNotEmpty()) {
            "D8 produced no classes*.dex for feature split '${cfg.splitName}' from ${programJars.size} JAR(s)"
        }
        for (dex in dexFiles) {
            entries[dex.fileName.toString()] = EntryData(Files.readAllBytes(dex), stored = true)
        }
        return true
    }

    private fun linkManifest(cfg: CliConfig, manifestXml: Path, linkedApk: Path) {
        BridgeSupport.runProcessChecked(
            "aapt2 link feature manifest",
            cfg.aapt2Bin.toAbsolutePath().toString(),
            "link",
            "-I",
            cfg.baseApk.toAbsolutePath().toString(),
            "-I",
            cfg.androidJar.toAbsolutePath().toString(),
            "--manifest",
            manifestXml.toAbsolutePath().toString(),
            "--min-sdk-version",
            cfg.minSdk.toString(),
            "--target-sdk-version",
            cfg.targetSdk.toString(),
            "-o",
            linkedApk.toAbsolutePath().toString(),
        )
    }

    private fun ingestLinkedManifest(linkedApk: Path, entries: TreeMap<String, EntryData>) {
        ZipFile(linkedApk.toFile()).use { zf ->
            val hasResEntries = zf.entries().asSequence()
                .any { !it.isDirectory && it.name.startsWith("res/") }
            val manifestEntry = requireNotNull(zf.getEntry("AndroidManifest.xml")) {
                "aapt2 link output missing AndroidManifest.xml: $linkedApk"
            }
            entries["AndroidManifest.xml"] = EntryData(
                zf.getInputStream(manifestEntry).use { it.readAllBytes() },
                stored = false,
            )
            if (hasResEntries) {
                for (ze in zf.entries().asIterator()) {
                    if (ze.isDirectory) continue
                    if (ze.name == "resources.arsc" || ze.name.startsWith("res/")) {
                        val stored = ze.name == "resources.arsc" ||
                            ze.method == java.util.zip.ZipEntry.STORED
                        entries[ze.name] = EntryData(
                            zf.getInputStream(ze).use { it.readAllBytes() },
                            stored = stored,
                        )
                    }
                }
            }
        }
    }

    private fun readBaseLibEntries(baseApk: Path): Set<String> =
        ZipFile(baseApk.toFile()).use { zf ->
            zf.entries().asSequence()
                .filter { !it.isDirectory && it.name.startsWith("lib/") && it.name.endsWith(".so") }
                .map { it.name }
                .toCollection(HashSet())
        }

    private fun ingestNativeLibs(
        nativeLibs: Map<String, Path>,
        baseLibEntries: Set<String>,
        entries: TreeMap<String, EntryData>,
    ) {
        for ((rel, path) in nativeLibs) {
            val zipPath = if (rel.startsWith("lib/")) rel else "lib/$rel"
            check(zipPath !in baseLibEntries) {
                "Feature native library $zipPath ($path) already exists in base APK"
            }
            entries[zipPath] = EntryData(Files.readAllBytes(path), stored = true)
        }
    }

    private fun ingestAssets(
        storedAssets: Map<String, Path>,
        compressedAssets: Map<String, Path>,
        storedAssetDirs: List<Pair<String, Path>>,
        entries: TreeMap<String, EntryData>,
    ) {
        for ((rel, path) in storedAssets) {
            val zipPath = if (rel.startsWith("assets/")) rel else "assets/$rel"
            entries[zipPath] = EntryData(Files.readAllBytes(path), stored = true)
        }
        for ((rel, path) in compressedAssets) {
            val zipPath = if (rel.startsWith("assets/")) rel else "assets/$rel"
            entries[zipPath] = EntryData(Files.readAllBytes(path), stored = false)
        }
        for ((rawPrefix, dir) in storedAssetDirs) {
            val prefix = rawPrefix.trim('/')
            val files = Files.walk(dir).use { stream ->
                stream.filter(Files::isRegularFile)
                    .sorted(compareBy { dir.relativize(it).toString().replace('\\', '/') })
                    .toList()
            }
            for (f in files) {
                val rel = dir.relativize(f).toString().replace('\\', '/')
                val full = if (prefix.isEmpty()) rel else "$prefix/$rel"
                val zipPath = if (full.startsWith("assets/")) full else "assets/$full"
                entries[zipPath] = EntryData(Files.readAllBytes(f), stored = true)
            }
        }
    }

    private fun writeDeterministicZip(entries: TreeMap<String, EntryData>, outZip: Path) {
        ZipOutputStream(
            BufferedOutputStream(FileOutputStream(outZip.toFile())),
            StandardCharsets.UTF_8,
        ).use { zos ->
            zos.setLevel(Deflater.BEST_COMPRESSION)
            for ((name, ed) in entries) {
                BridgeSupport.writeZipEntry(zos, name, ed.bytes, stored = ed.stored)
            }
        }
    }

    private fun runZipAlign(zipalignBin: Path, inApk: Path, outApk: Path) {
        BridgeSupport.runProcessChecked(
            "zipalign",
            zipalignBin.toAbsolutePath().toString(),
            "-P",
            "16",
            "-f",
            "4",
            inApk.toString(),
            outApk.toString(),
        )
    }

    private fun signApk(alignedApk: Path, cfg: CliConfig) {
        val signing = BridgeSupport.loadSigningKey(
            cfg.keystore,
            cfg.storePass,
            cfg.keyAlias,
            cfg.keyPass,
        )
        Files.createDirectories(cfg.outApk.toAbsolutePath().parent)
        val signerConfig = ApkSigner.SignerConfig.Builder(
            cfg.keyAlias,
            KeyConfig.Jca(signing.privateKey),
            signing.certificates,
        ).build()
        ApkSigner.Builder(listOf(signerConfig))
            .setInputApk(alignedApk.toFile())
            .setOutputApk(cfg.outApk.toFile())
            .setMinSdkVersion(cfg.minSdk)
            .setV1SigningEnabled(false)
            .setV2SigningEnabled(true)
            .setV3SigningEnabled(true)
            .setAlignmentPreserved(true)
            .setLibraryPageAlignmentBytes(16384)
            .build()
            .sign()
    }

    private fun runProcessCapture(
        description: String,
        errFile: Path,
        vararg args: String,
    ): String {
        val proc = ProcessBuilder(*args)
            .redirectError(errFile.toFile())
            .start()
        val stdout = proc.inputStream.use { it.readAllBytes() }.toString(StandardCharsets.UTF_8)
        val rc = proc.waitFor()
        if (rc != 0) {
            val stderr = if (Files.exists(errFile)) {
                Files.readString(errFile, StandardCharsets.UTF_8)
            } else {
                ""
            }
            error("$description failed with exit code $rc:\n$stderr")
        }
        return stdout
    }

    private fun isDexClassEntry(name: String): Boolean = name.endsWith(".class") &&
        !name.startsWith("META-INF/") &&
        name != "module-info.class"

    private fun escapeXmlAttr(value: String): String = value
        .replace("&", "&amp;")
        .replace("\"", "&quot;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
}

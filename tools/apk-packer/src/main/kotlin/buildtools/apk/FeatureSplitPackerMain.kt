package buildtools.apk

import buildtools.apk.ApkZipSupport.EntryData
import buildtools.common.ArgParser
import com.android.tools.r8.CompilationMode
import com.android.tools.r8.D8
import com.android.tools.r8.D8Command
import com.android.tools.r8.OutputMode
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.TreeMap
import java.util.zip.ZipFile

/**
 * Deterministic Android dynamic feature split APK assembler enforcing:
 *  1. Hard `.class` path overlap rejection between feature JARs and base JARs
 *  2. Feature-exclusive DEX compilation via D8 against base classpath + android.jar
 *  3. SPI relocation from META-INF/services/<fqcn> into assets/<prefix>/<split>/<fqcn>
 *  4. Dynamic feature AndroidManifest.xml linked via `aapt2 link -I <base_apk>`
 *  5. Feature-exclusive AAR JNI `.so` extraction + explicit `.so` + stored/compressed assets
 *  6. 16 KB ELF page alignment via `zipalign -P 16 -f 4` and apksig v2/v3 signing
 */
object FeatureSplitPackerMain {
    private val SPLIT_NAME_RE = Regex("^[A-Za-z][A-Za-z0-9_]*$")
    private val PKG_NAME_RE = Regex("""\bname='([^']+)'""")
    private val VERSION_CODE_RE = Regex("""\bversionCode='([^']*)'""")
    private val VERSION_NAME_RE = Regex("""\bversionName='([^']*)'""")
    private const val META_INF_SERVICES_PREFIX = "META-INF/services/"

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
        val signing: ApkZipSupport.SigningConfig,
        val targetSdk: Int,
        val titleResource: String,
        val spiAssetPrefix: String,
        val release: Boolean,
        val dexZip: Path?,
        val linkedResourcesApk: Path?,
        val manifestComponentsFile: Path?,
        val resourcePackage: String,
        val resourcePackageId: Int,
        val resourceFiles: Map<String, Path>,
        val baseJars: List<Path>,
        val featureJars: List<Path>,
        val abiFilters: Set<String>,
        val aarNativeLibZips: List<Path>,
        val excludedNativeLibs: Set<String>,
        val nativeLibs: Map<String, Path>,
        val storedAssets: Map<String, Path>,
        val compressedAssets: Map<String, Path>,
        val storedAssetDirs: List<Pair<String, Path>>,
        val compressedAssetDirs: List<Pair<String, Path>>,
        val outApk: Path,
    )

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(rawArgs)
        val scan = assertNoClassOverlap(cfg.splitName, cfg.baseJars, cfg.featureJars)
        val baseLibEntries = readBaseLibEntries(cfg.baseApk) + cfg.excludedNativeLibs

        val entries = TreeMap<String, EntryData>()
        for ((assetPath, content) in collectRelocatedServices(
            cfg.featureJars,
            cfg.spiAssetPrefix,
            cfg.splitName,
        )) {
            entries[assetPath] = EntryData(content, stored = false)
        }

        extractAarNativeLibs(cfg.aarNativeLibZips, cfg.abiFilters, baseLibEntries, entries)
        ingestNativeLibs(cfg.nativeLibs, baseLibEntries, entries)
        ApkZipSupport.ingestAssets(
            cfg.storedAssets,
            cfg.compressedAssets,
            cfg.storedAssetDirs,
            cfg.compressedAssetDirs,
            entries,
        )

        val workDir = Files.createTempDirectory("feature-split-packer-")
        try {
            val rJar = assembleManifestAndResources(cfg, scan, workDir, entries)
            if (cfg.dexZip != null) {
                ApkZipSupport.ingestDexZip(cfg.dexZip, entries)
            } else {
                val programJars = if (rJar != null) {
                    assertNoClassOverlap(cfg.splitName, cfg.baseJars, listOf(rJar))
                    scan.programJarsWithClasses + listOf(rJar)
                } else {
                    scan.programJarsWithClasses
                }
                if (programJars.isNotEmpty()) {
                    compileDex(cfg, programJars, workDir, entries)
                }
            }

            val unaligned = workDir.resolve("unaligned.apk")
            ApkZipSupport.writeDeterministicZip(entries, unaligned)
            val aligned = workDir.resolve("aligned.apk")
            ApkZipSupport.runZipAlign(cfg.zipalignBin, unaligned, aligned)
            ApkZipSupport.signApk(aligned, cfg.outApk, cfg.signing)
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private fun assembleManifestAndResources(
        cfg: CliConfig,
        scan: ClassScanResult,
        workDir: Path,
        entries: TreeMap<String, EntryData>,
    ): Path? {
        cfg.linkedResourcesApk?.let { prelinked ->
            FeatureSplitResources.ingestLinkedApk(
                prelinked,
                entries,
                hasCompiledResources = true,
            )
            return null
        }
        val badging = ApkZipSupport.runProcessCapture(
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
        val hasResources = cfg.resourceFiles.isNotEmpty()
        val hasCode = cfg.dexZip != null || scan.programJarsWithClasses.isNotEmpty() || hasResources
        val manifestXmlPath = workDir.resolve("AndroidManifest.xml")
        Files.writeString(
            manifestXmlPath,
            buildFeatureManifestXml(
                meta = baseMeta,
                splitName = cfg.splitName,
                minSdk = cfg.signing.minSdk,
                targetSdk = cfg.targetSdk,
                titleResource = cfg.titleResource,
                hasCode = hasCode,
                componentsXml = componentsXml,
            ),
            StandardCharsets.UTF_8,
        )

        val compiledResZip = if (hasResources) {
            FeatureSplitResources.compile(cfg.aapt2Bin, cfg.resourceFiles, workDir)
        } else {
            null
        }
        val rJavaDir = if (hasResources) workDir.resolve("r-java") else null
        val linkedApk = workDir.resolve("linked.apk")
        FeatureSplitResources.link(
            aapt2Bin = cfg.aapt2Bin,
            baseApk = cfg.baseApk,
            androidJar = cfg.androidJar,
            manifestXml = manifestXmlPath,
            minSdk = cfg.signing.minSdk,
            targetSdk = cfg.targetSdk,
            resourcePackage = cfg.resourcePackage,
            resourcePackageId = cfg.resourcePackageId,
            compiledResZip = compiledResZip,
            rJavaDir = rJavaDir,
            linkedApk = linkedApk,
        )
        FeatureSplitResources.ingestLinkedApk(
            linkedApk,
            entries,
            hasCompiledResources = hasResources,
        )
        return rJavaDir?.let {
            FeatureSplitResources.compileGeneratedRJar(cfg.splitName, it, workDir)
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

        val dexZip = parser.path("--dex-zip")
        val linkedResourcesApk = parser.path("--linked-resources-apk")
        val resourcePackage = parser.string("--resource-package", "")
        val resourcePackageId = FeatureSplitResources.parsePackageId(
            parser.string("--resource-package-id", "0x80"),
        )
        val resourceFiles = parser.keyPaths("--resource-file")
        require(linkedResourcesApk == null || resourceFiles.isEmpty()) {
            "--linked-resources-apk cannot be combined with --resource-file"
        }
        require(resourceFiles.isEmpty() || resourcePackage.isNotEmpty()) {
            "--resource-file requires --resource-package"
        }
        require(dexZip == null || resourceFiles.isEmpty()) {
            "--dex-zip with feature resources requires --linked-resources-apk (link resources before R8)"
        }

        val cfg = CliConfig(
            splitName = splitName,
            baseApk = parser.requirePath("--base-apk"),
            androidJar = parser.requirePath("--android-jar"),
            aapt2Bin = parser.requirePath("--aapt2"),
            zipalignBin = parser.requirePath("--zipalign"),
            signing = ApkZipSupport.SigningConfig(
                keystore = parser.requirePath("--keystore"),
                storePass = parser.string("--store-pass", "android"),
                keyAlias = parser.string("--key-alias", "androiddebugkey"),
                keyPass = parser.string("--key-pass", "android"),
                minSdk = parser.int("--min-sdk", 29),
            ),
            targetSdk = parser.int("--target-sdk", 37),
            titleResource = titleResource,
            spiAssetPrefix = spiPrefix,
            release = parser.hasSwitch("--release"),
            dexZip = dexZip,
            linkedResourcesApk = linkedResourcesApk,
            manifestComponentsFile = parser.path("--manifest-components-file"),
            resourcePackage = resourcePackage,
            resourcePackageId = resourcePackageId,
            resourceFiles = resourceFiles,
            baseJars = parser.paths("--base-jar"),
            featureJars = parser.paths("--feature-jar"),
            abiFilters = parser.strings("--abi-filter").toCollection(LinkedHashSet()),
            aarNativeLibZips = parser.paths("--aar-native-libs-zip"),
            excludedNativeLibs = parser.strings("--excluded-native-lib")
                .map { rel -> if (rel.startsWith("lib/")) rel else "lib/${rel.trimStart('/')}" }
                .toSet(),
            nativeLibs = parser.keyPaths("--native-lib"),
            storedAssets = parser.keyPaths("--stored-asset"),
            compressedAssets = parser.keyPaths("--compressed-asset"),
            storedAssetDirs = parser.keyPathPairs("--stored-asset-dir"),
            compressedAssetDirs = parser.keyPathPairs("--compressed-asset-dir"),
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
        return BaseApkMetadata(
            packageName = pkg,
            versionCode = VERSION_CODE_RE.find(pkgLine)?.groupValues?.get(1).orEmpty(),
            versionName = VERSION_NAME_RE.find(pkgLine)?.groupValues?.get(1).orEmpty(),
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
                append("\n    android:versionCode=\"${escapeXmlAttr(meta.versionCode)}\"")
            }
            if (meta.versionName.isNotEmpty()) {
                append("\n    android:versionName=\"${escapeXmlAttr(meta.versionName)}\"")
            }
        }
        val expandedComponents = componentsXml.replace("\${applicationId}", meta.packageName)
        val appBlock = if (expandedComponents.isBlank()) {
            "    <application android:hasCode=\"$hasCode\" />"
        } else {
            val indented = expandedComponents.lines().joinToString("\n") { line ->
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
                        baseClasses[ze.name]?.let { baseJar ->
                            overlaps.putIfAbsent(ze.name, jar to baseJar)
                        }
                    }
                }
            }
            if (jarHasClasses) programJarsWithClasses.add(jar)
        }

        if (overlaps.isNotEmpty()) {
            val sample = overlaps.entries.take(20).joinToString("\n") { (cls, jars) ->
                "  $cls (feature=${jars.first}, base=${jars.second})"
            }
            val extra = if (overlaps.size > 20) "\n  ... and ${overlaps.size - 20} more" else ""
            error(
                "Feature split '$splitName' has ${overlaps.size} class(es) overlapping " +
                    "with base_deps:\n" + sample + extra,
            )
        }
        return ClassScanResult(programJarsWithClasses, totalFeatureClasses)
    }

    internal fun collectRelocatedServices(
        featureJars: List<Path>,
        spiAssetPrefix: String,
        splitName: String,
    ): Map<String, ByteArray> {
        val services = TreeMap<String, MutableSet<String>>()
        for (jar in featureJars) {
            ZipFile(jar.toFile()).use { zf ->
                for (ze in zf.entries().asIterator()) {
                    val name = ze.name
                    if (!ze.isDirectory &&
                        name.startsWith(META_INF_SERVICES_PREFIX) &&
                        name.length > META_INF_SERVICES_PREFIX.length
                    ) {
                        val fqcn = name.removePrefix(META_INF_SERVICES_PREFIX)
                        ApkZipSupport.addServiceLines(
                            services,
                            fqcn,
                            zf.getInputStream(ze).use { it.readAllBytes() },
                        )
                    }
                }
            }
        }
        val normPrefix = spiAssetPrefix.trim('/')
        val out = TreeMap<String, ByteArray>()
        for ((fqcn, impls) in services) {
            if (impls.isEmpty()) continue
            val payload = impls.sorted()
                .joinToString("\n", postfix = "\n")
                .toByteArray(StandardCharsets.UTF_8)
            out["assets/$normPrefix/$splitName/$fqcn"] = payload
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
            .setMinApiLevel(cfg.signing.minSdk)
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

    private fun isDexClassEntry(name: String): Boolean = name.endsWith(".class") &&
        !name.startsWith("META-INF/") &&
        name != "module-info.class"

    private fun escapeXmlAttr(value: String): String = value
        .replace("&", "&amp;")
        .replace("\"", "&quot;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
}

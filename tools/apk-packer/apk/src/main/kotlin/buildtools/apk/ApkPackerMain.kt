package buildtools.apk

import buildtools.apk.ApkZipSupport.EntryData
import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import com.android.tools.profgen.Apk
import com.android.tools.profgen.ArtProfile
import com.android.tools.profgen.ArtProfileSerializer
import com.android.tools.profgen.Diagnostics
import com.android.tools.profgen.HumanReadableProfile
import com.android.tools.profgen.ObfuscationMap
import com.android.tools.profgen.save
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.TreeMap
import java.util.zip.ZipEntry
import java.util.zip.ZipFile

/**
 * Deterministic APK assembler enforcing:
 *  1. META-INF/services/ line-level concatenation (never last-one-wins overwrite)
 *  2. ZIP_STORED binary assets, ZIP_DEFLATED compressed assets, ZIP_STORED classes*.dex and .so libs
 *  3. ART Baseline Profile compilation (assets/dexopt/baseline.prof + baseline.profm) via profgen
 *  4. 16 KB ELF page alignment via zipalign -P 16 -f 4
 *  5. APK Signature Scheme v2/v3 via apksig preserving 16 KB alignment
 */
object ApkPackerMain {
    private data class CliConfig(
        val baseApk: Path,
        val dexZip: Path?,
        val javaResourcesJar: Path?,
        val baselineProf: Path?,
        val zipalignBin: Path,
        val signing: ApkZipSupport.SigningConfig,
        val outApk: Path,
        val resourceJars: List<Path>,
        val aarNativeLibZips: List<Path>,
        val abiFilters: Set<String>,
        val storedAssets: Map<String, Path>,
        val compressedAssets: Map<String, Path>,
        val storedAssetDirs: List<Pair<String, Path>>,
        val compressedAssetDirs: List<Pair<String, Path>>,
        val nativeLibs: Map<String, Path>,
    )

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(rawArgs)
        val entries = TreeMap<String, EntryData>()
        val services = TreeMap<String, MutableSet<String>>()
        val replaceDex = cfg.dexZip != null

        ingestBaseApk(cfg.baseApk, replaceDex, cfg.abiFilters, entries, services)
        cfg.javaResourcesJar?.let { ingestJavaResources(it, entries, services) }
        ApkZipSupport.extractAarNativeLibs(
            cfg.aarNativeLibZips,
            cfg.abiFilters,
            emptySet(),
            entries,
        )
        cfg.dexZip?.let { ApkZipSupport.ingestDexZip(it, entries) }
        mergeServices(cfg.resourceJars, services, entries)
        ApkZipSupport.ingestAssets(
            cfg.storedAssets,
            cfg.compressedAssets,
            cfg.storedAssetDirs,
            cfg.compressedAssetDirs,
            entries,
        )
        ingestNativeLibs(cfg.nativeLibs, entries)

        val workDir = Files.createTempDirectory("apk-packer-")
        try {
            cfg.baselineProf?.let { prof ->
                compileBaselineProfile(prof, cfg.dexZip ?: cfg.baseApk, workDir, entries)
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

    private fun parseArgs(rawArgs: Array<String>): CliConfig {
        val parser = ArgParser.parse(rawArgs)
        val cfg = CliConfig(
            baseApk = parser.requirePath("--base-apk"),
            dexZip = parser.path("--dex-zip"),
            javaResourcesJar = parser.path("--java-resources-jar"),
            baselineProf = parser.path("--baseline-prof"),
            zipalignBin = parser.requirePath("--zipalign"),
            signing = ApkZipSupport.parseSigningConfig(parser),
            outApk = parser.requirePath("--out-apk"),
            resourceJars = parser.paths("--resource-jar"),
            aarNativeLibZips = parser.paths("--aar-native-libs-zip"),
            abiFilters = parser.strings("--abi-filter").toCollection(LinkedHashSet()),
            storedAssets = parser.keyPaths("--stored-asset"),
            compressedAssets = parser.keyPaths("--compressed-asset"),
            storedAssetDirs = parser.keyPathPairs("--stored-asset-dir"),
            compressedAssetDirs = parser.keyPathPairs("--compressed-asset-dir"),
            nativeLibs = parser.keyPaths("--native-lib"),
        )
        parser.requireAllConsumed()
        return cfg
    }

    private fun ingestBaseApk(
        baseApk: Path,
        replaceDex: Boolean,
        abiFilters: Set<String>,
        entries: TreeMap<String, EntryData>,
        services: TreeMap<String, MutableSet<String>>,
    ) {
        ZipFile(baseApk.toFile()).use { zf ->
            for (ze in zf.entries().asIterator()) {
                if (ze.isDirectory) continue
                val name = ze.name
                if (BridgeSupport.isApkSignatureEntry(name) ||
                    name == "assets/empty_asset_generated_by_bazel~"
                ) {
                    continue
                }
                if (abiFilters.isNotEmpty() && name.startsWith("lib/")) {
                    val abi = name.removePrefix("lib/").substringBefore('/')
                    if (abi !in abiFilters) continue
                }
                val isDex = name.startsWith("classes") && name.endsWith(".dex")
                if (isDex && replaceDex) continue
                val data = zf.getInputStream(ze).use { it.readAllBytes() }
                if (name.startsWith("META-INF/services/")) {
                    ApkZipSupport.addServiceLines(services, name, data)
                    continue
                }
                val stored = isDex ||
                    name == "resources.arsc" ||
                    name.endsWith(".so") ||
                    ze.method == ZipEntry.STORED
                entries[name] = EntryData(data, stored)
            }
        }
    }

    private fun ingestJavaResources(
        deployJar: Path,
        entries: TreeMap<String, EntryData>,
        services: TreeMap<String, MutableSet<String>>,
    ) {
        ZipFile(deployJar.toFile()).use { zf ->
            for (ze in zf.entries().asIterator()) {
                if (ze.isDirectory) continue
                val name = ze.name
                if (!ApkZipSupport.isJavaResourcePath(name)) continue
                if (name.startsWith("META-INF/services/")) {
                    if (name.length > "META-INF/services/".length) {
                        ApkZipSupport.addServiceLines(
                            services,
                            name,
                            zf.getInputStream(ze).use { it.readAllBytes() },
                        )
                    }
                    continue
                }
                if (name !in entries) {
                    val data = zf.getInputStream(ze).use { it.readAllBytes() }
                    entries[name] = EntryData(data, stored = name.endsWith(".so"))
                }
            }
        }
    }

    private fun mergeServices(
        resourceJars: List<Path>,
        services: TreeMap<String, MutableSet<String>>,
        entries: TreeMap<String, EntryData>,
    ) {
        for (jar in resourceJars) {
            ZipFile(jar.toFile()).use { zf ->
                for (ze in zf.entries().asIterator()) {
                    val name = ze.name
                    if (!ze.isDirectory &&
                        name.startsWith("META-INF/services/") &&
                        name.length > "META-INF/services/".length
                    ) {
                        ApkZipSupport.addServiceLines(
                            services,
                            name,
                            zf.getInputStream(ze).use { it.readAllBytes() },
                        )
                    }
                }
            }
        }
        for ((name, lines) in services) {
            val content = lines.sorted().joinToString("\n", postfix = "\n")
            entries[name] = EntryData(content.toByteArray(StandardCharsets.UTF_8), false)
        }
    }

    private fun ingestNativeLibs(
        nativeLibs: Map<String, Path>,
        entries: TreeMap<String, EntryData>,
    ) {
        for ((rel, path) in nativeLibs) {
            val zipPath = if (rel.startsWith("lib/")) rel else "lib/$rel"
            entries[zipPath] = EntryData(Files.readAllBytes(path), true)
        }
    }

    private fun compileBaselineProfile(
        baselineProf: Path,
        dexSource: Path,
        workDir: Path,
        entries: TreeMap<String, EntryData>,
    ) {
        val hrp = requireNotNull(
            HumanReadableProfile(
                baselineProf.toFile(),
                Diagnostics { err -> System.err.println("profgen: $err") },
            ),
        ) { "Failed to parse baseline profile: $baselineProf" }
        val profile = ArtProfile(hrp, ObfuscationMap.Empty, Apk(dexSource.toFile(), "base.apk"))
        val profOut = workDir.resolve("baseline.prof")
        val profmOut = workDir.resolve("baseline.profm")
        profile.save(profOut.toFile(), ArtProfileSerializer.V0_1_5_S)
        profile.save(profmOut.toFile(), ArtProfileSerializer.METADATA_0_0_2)
        entries["assets/dexopt/baseline.prof"] = EntryData(Files.readAllBytes(profOut), true)
        entries["assets/dexopt/baseline.profm"] = EntryData(Files.readAllBytes(profmOut), true)
    }
}

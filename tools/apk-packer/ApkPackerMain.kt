package buildtools.apk

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import com.android.apksig.ApkSigner
import com.android.apksig.KeyConfig
import com.android.tools.profgen.Apk
import com.android.tools.profgen.ArtProfile
import com.android.tools.profgen.ArtProfileSerializer
import com.android.tools.profgen.Diagnostics
import com.android.tools.profgen.HumanReadableProfile
import com.android.tools.profgen.ObfuscationMap
import com.android.tools.profgen.save
import java.io.BufferedOutputStream
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.security.KeyStore
import java.security.PrivateKey
import java.security.cert.X509Certificate
import java.util.TreeMap
import java.util.zip.CRC32
import java.util.zip.Deflater
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

/**
 * Deterministic APK assembler enforcing:
 *  1. META-INF/services/ line-level concatenation (never last-one-wins overwrite)
 *  2. ZIP_STORED binary assets, ZIP_DEFLATED compressed assets, ZIP_STORED classes*.dex and .so libs
 *  3. ART Baseline Profile compilation (assets/dexopt/baseline.prof + baseline.profm) via profgen
 *  4. 16 KB ELF page alignment via zipalign -P 16 -f 4
 *  5. APK Signature Scheme v2/v3 via apksig preserving 16 KB alignment
 */
object ApkPackerMain {
    private class EntryData(val bytes: ByteArray, val stored: Boolean)

    private data class CliConfig(
        val baseApk: Path,
        val dexZip: Path?,
        val baselineProf: Path?,
        val zipalignBin: Path,
        val keystore: Path,
        val storePass: String,
        val keyAlias: String,
        val keyPass: String,
        val minSdk: Int,
        val outApk: Path,
        val resourceJars: List<Path>,
        val abiFilters: Set<String>,
        val storedAssets: Map<String, Path>,
        val compressedAssets: Map<String, Path>,
        val storedAssetDirs: List<Pair<String, Path>>,
        val nativeLibs: Map<String, Path>,
    )

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(rawArgs)
        val entries = TreeMap<String, EntryData>()
        val services = TreeMap<String, LinkedHashSet<String>>()
        val replaceDex = cfg.dexZip != null

        ingestBaseApk(cfg.baseApk, replaceDex, cfg.abiFilters, entries, services)
        cfg.dexZip?.let { ingestDexZip(it, entries) }
        mergeServices(cfg.resourceJars, services, entries)
        ingestAssets(cfg.storedAssets, cfg.compressedAssets, cfg.storedAssetDirs, entries)
        ingestNativeLibs(cfg.nativeLibs, entries)

        val workDir = Files.createTempDirectory("apk-packer-")
        try {
            cfg.baselineProf?.let { prof ->
                compileBaselineProfile(prof, cfg.dexZip ?: cfg.baseApk, workDir, entries)
            }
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
        val parser = ArgParser.parse(rawArgs)
        val cfg = CliConfig(
            baseApk = parser.requirePath("--base-apk"),
            dexZip = parser.path("--dex-zip"),
            baselineProf = parser.path("--baseline-prof"),
            zipalignBin = parser.requirePath("--zipalign"),
            keystore = parser.requirePath("--keystore"),
            storePass = parser.string("--store-pass", "android"),
            keyAlias = parser.string("--key-alias", "androiddebugkey"),
            keyPass = parser.string("--key-pass", "android"),
            minSdk = parser.int("--min-sdk", 29),
            outApk = parser.requirePath("--out-apk"),
            resourceJars = parser.paths("--resource-jar"),
            abiFilters = parser.strings("--abi-filter").toCollection(LinkedHashSet()),
            storedAssets = parser.keyPaths("--stored-asset"),
            compressedAssets = parser.keyPaths("--compressed-asset"),
            storedAssetDirs = parser.keyPathPairs("--stored-asset-dir"),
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
        services: TreeMap<String, LinkedHashSet<String>>,
    ) {
        ZipFile(baseApk.toFile()).use { zf ->
            for (ze in zf.entries().asIterator()) {
                if (ze.isDirectory) continue
                val name = ze.name
                if (name.startsWith("META-INF/MANIFEST.MF") ||
                    name == "assets/empty_asset_generated_by_bazel~" ||
                    name.endsWith(".SF") ||
                    name.endsWith(".RSA") ||
                    name.endsWith(".EC") ||
                    name.endsWith(".DSA")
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
                    addServiceLines(services, name, data)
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

    private fun ingestDexZip(dexZip: Path, entries: TreeMap<String, EntryData>) {
        ZipFile(dexZip.toFile()).use { zf ->
            for (ze in zf.entries().asIterator()) {
                if (!ze.isDirectory && ze.name.endsWith(".dex")) {
                    entries[ze.name] =
                        EntryData(zf.getInputStream(ze).use { it.readAllBytes() }, true)
                }
            }
        }
    }

    private fun mergeServices(
        resourceJars: List<Path>,
        services: TreeMap<String, LinkedHashSet<String>>,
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
                        addServiceLines(
                            services,
                            name,
                            zf.getInputStream(ze).use {
                                it.readAllBytes()
                            },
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

    private fun ingestAssets(
        storedAssets: Map<String, Path>,
        compressedAssets: Map<String, Path>,
        storedAssetDirs: List<Pair<String, Path>>,
        entries: TreeMap<String, EntryData>,
    ) {
        for ((rel, path) in storedAssets) {
            val zipPath = if (rel.startsWith("assets/")) rel else "assets/$rel"
            entries[zipPath] = EntryData(Files.readAllBytes(path), true)
        }
        for ((rel, path) in compressedAssets) {
            val zipPath = if (rel.startsWith("assets/")) rel else "assets/$rel"
            entries[zipPath] = EntryData(Files.readAllBytes(path), false)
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
                entries[zipPath] = EntryData(Files.readAllBytes(f), true)
            }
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
                Diagnostics { err ->
                    System.err.println("profgen: $err")
                },
            ),
        ) { "Failed to parse baseline profile: $baselineProf" }
        val profApk = Apk(dexSource.toFile(), "base.apk")
        val profile = ArtProfile(hrp, ObfuscationMap.Empty, profApk)
        val profOut = workDir.resolve("baseline.prof")
        val profmOut = workDir.resolve("baseline.profm")
        profile.save(profOut.toFile(), ArtProfileSerializer.V0_1_5_S)
        profile.save(profmOut.toFile(), ArtProfileSerializer.METADATA_0_0_2)
        entries["assets/dexopt/baseline.prof"] = EntryData(Files.readAllBytes(profOut), true)
        entries["assets/dexopt/baseline.profm"] = EntryData(Files.readAllBytes(profmOut), true)
    }

    private fun writeDeterministicZip(entries: TreeMap<String, EntryData>, outZip: Path) {
        ZipOutputStream(
            BufferedOutputStream(FileOutputStream(outZip.toFile())),
            StandardCharsets.UTF_8,
        ).use { zos ->
            zos.setLevel(Deflater.BEST_COMPRESSION)
            for ((name, ed) in entries) {
                val ze = ZipEntry(name).apply {
                    timeLocal = BridgeSupport.FIXED_ZIP_TIME
                    if (ed.stored) {
                        method = ZipEntry.STORED
                        size = ed.bytes.size.toLong()
                        compressedSize = ed.bytes.size.toLong()
                        crc = CRC32().apply { update(ed.bytes) }.value
                    } else {
                        method = ZipEntry.DEFLATED
                    }
                }
                zos.putNextEntry(ze)
                zos.write(ed.bytes)
                zos.closeEntry()
            }
        }
    }

    private fun runZipAlign(zipalignBin: Path, inApk: Path, outApk: Path) {
        val rc = ProcessBuilder(
            zipalignBin.toAbsolutePath().toString(),
            "-P",
            "16",
            "-f",
            "4",
            inApk.toString(),
            outApk.toString(),
        ).inheritIO().start().waitFor()
        check(rc == 0) { "zipalign failed with exit code $rc" }
    }

    private fun signApk(alignedApk: Path, cfg: CliConfig) {
        val ks = KeyStore.getInstance(cfg.keystore.toFile(), cfg.storePass.toCharArray())
        val privKey = ks.getKey(cfg.keyAlias, cfg.keyPass.toCharArray()) as PrivateKey
        val certs = ks.getCertificateChain(cfg.keyAlias).map { it as X509Certificate }

        Files.createDirectories(cfg.outApk.toAbsolutePath().parent)
        val signerConfig = ApkSigner.SignerConfig.Builder(
            cfg.keyAlias,
            KeyConfig.Jca(privKey),
            certs,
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

    private fun addServiceLines(
        services: TreeMap<String, LinkedHashSet<String>>,
        name: String,
        data: ByteArray,
    ) {
        val set = services.computeIfAbsent(name) { LinkedHashSet() }
        String(data, StandardCharsets.UTF_8)
            .lineSequence()
            .map { it.trim() }
            .filter { it.isNotEmpty() && !it.startsWith("#") }
            .forEach(set::add)
    }
}

package buildtools.apk

import com.android.builder.internal.packaging.AabFlinger
import com.android.bundle.Config
import com.android.tools.build.bundletool.commands.BuildBundleCommand
import com.android.tools.build.bundletool.commands.ValidateBundleCommand
import com.google.common.collect.ImmutableList
import java.io.BufferedOutputStream
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.security.KeyStore
import java.security.PrivateKey
import java.security.cert.X509Certificate
import java.time.LocalDateTime
import java.util.Locale
import java.util.TreeSet
import java.util.zip.CRC32
import java.util.zip.Deflater
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

/**
 * Deterministic Android App Bundle (.aab) assembler built from a packed APK:
 *  1. Converts AndroidManifest.xml, resources.arsc, and res/ to proto format via `aapt2 convert`
 *  2. Streams DEX, native libs, assets, and Java resources into an AAB base module zip
 *  3. Promotes assets/dexopt/baseline.prof{,m} into bundle metadata profiles
 *  4. Builds & validates the .aab via bundletool (16 KB native libs + stored assets)
 *  5. Signs with AGP's AabFlinger when --keystore is supplied
 */
object AabPackerMain {
    private const val PROFILE_META_DIR = "com.android.tools.build.profiles"
    private const val BASELINE_PROF_ASSET = "assets/dexopt/baseline.prof"
    private const val BASELINE_PROFM_ASSET = "assets/dexopt/baseline.profm"
    private val FIXED_ZIP_TIME: LocalDateTime = LocalDateTime.of(1980, 1, 1, 0, 0, 0)

    private data class CliConfig(
        val inputApk: Path,
        val aapt2Bin: Path,
        val outAab: Path,
        val minSdk: Int,
        val keystore: Path?,
        val storePass: String,
        val keyAlias: String,
        val keyPass: String,
    )

    private data class StagedInputs(
        val baseZip: Path,
        val uncompressedAssetGlobs: List<String>,
        val baselineProf: Path?,
        val baselineProfm: Path?,
    )

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(expandArgs(rawArgs))
        val workDir = Files.createTempDirectory("aab-packer-")
        try {
            val resApk = workDir.resolve("res-only.apk")
            extractResourcesApk(cfg.inputApk, resApk)
            val protoApk = workDir.resolve("proto-res.apk")
            convertResourcesToProto(cfg.aapt2Bin, resApk, protoApk)

            val staged = assembleBaseModule(cfg.inputApk, protoApk, workDir)
            val bundleConfig = buildBundleConfig(staged.uncompressedAssetGlobs)
            val willSign = cfg.keystore != null
            val targetBundle = if (willSign) workDir.resolve("unsigned.aab") else cfg.outAab
            Files.createDirectories(targetBundle.toAbsolutePath().parent)

            val builder = BuildBundleCommand.builder()
                .setOutputPath(targetBundle)
                .setOverwriteOutput(true)
                .setModulesPaths(ImmutableList.of(staged.baseZip))
                .setBundleConfig(bundleConfig)
                .setUncompressedBundle(willSign)
            staged.baselineProf?.let {
                builder.addMetadataFile(PROFILE_META_DIR, "baseline.prof", it)
            }
            staged.baselineProfm?.let {
                builder.addMetadataFile(PROFILE_META_DIR, "baseline.profm", it)
            }
            builder.build().execute()

            ValidateBundleCommand.builder()
                .setBundlePath(targetBundle)
                .build()
                .execute()

            if (cfg.keystore != null) {
                signAab(targetBundle, cfg)
            }
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private fun parseArgs(args: List<String>): CliConfig {
        var inputApk: Path? = null
        var aapt2Bin: Path? = null
        var outAab: Path? = null
        var minSdk = 29
        var keystore: Path? = null
        var storePass = "android"
        var keyAlias = "androiddebugkey"
        var keyPass = "android"

        var i = 0
        while (i < args.size) {
            when (val flag = args[i]) {
                "--apk" -> inputApk = Path.of(args[++i])
                "--aapt2" -> aapt2Bin = Path.of(args[++i])
                "--out-aab" -> outAab = Path.of(args[++i])
                "--min-sdk" -> minSdk = args[++i].toInt()
                "--keystore" -> keystore = Path.of(args[++i])
                "--store-pass" -> storePass = args[++i]
                "--key-alias" -> keyAlias = args[++i]
                "--key-pass" -> keyPass = args[++i]
                else -> error("Unknown flag: $flag")
            }
            i++
        }
        return CliConfig(
            inputApk = requireNotNull(inputApk) { "Missing --apk" },
            aapt2Bin = requireNotNull(aapt2Bin) { "Missing --aapt2" },
            outAab = requireNotNull(outAab) { "Missing --out-aab" },
            minSdk = minSdk,
            keystore = keystore,
            storePass = storePass,
            keyAlias = keyAlias,
            keyPass = keyPass,
        )
    }

    private fun extractResourcesApk(inputApk: Path, outResApk: Path) {
        ZipFile(inputApk.toFile()).use { zf ->
            val names = zf.entries().asSequence()
                .filter { !it.isDirectory }
                .map { it.name }
                .filter {
                    it == "AndroidManifest.xml" ||
                        it == "resources.arsc" ||
                        it.startsWith("res/")
                }
                .sorted()
                .toList()
            ZipOutputStream(BufferedOutputStream(FileOutputStream(outResApk.toFile()))).use { zos ->
                for (name in names) {
                    val ze = zf.getEntry(name)
                    val bytes = zf.getInputStream(ze).use { it.readAllBytes() }
                    writeStoredEntry(zos, name, bytes)
                }
            }
        }
    }

    private fun convertResourcesToProto(aapt2Bin: Path, inResApk: Path, outProtoApk: Path) {
        val rc = ProcessBuilder(
            aapt2Bin.toAbsolutePath().toString(),
            "convert",
            "--output-format",
            "proto",
            "-o",
            outProtoApk.toString(),
            inResApk.toString(),
        ).inheritIO().start().waitFor()
        check(rc == 0) { "aapt2 convert --output-format proto failed with exit code $rc" }
    }

    private fun assembleBaseModule(inputApk: Path, protoApk: Path, workDir: Path): StagedInputs {
        val baseZip = workDir.resolve("base.zip")
        val uncompressedAssets = TreeSet<String>()
        var baselineProf: Path? = null
        var baselineProfm: Path? = null

        ZipFile(protoApk.toFile()).use { protoZf ->
            ZipFile(inputApk.toFile()).use { apkZf ->
                ZipOutputStream(
                    BufferedOutputStream(FileOutputStream(baseZip.toFile())),
                ).use { zos ->
                    zos.setLevel(Deflater.NO_COMPRESSION)
                    copyProtoEntries(protoZf, zos)
                    val apkNames = apkZf.entries().asSequence()
                        .filter { !it.isDirectory }
                        .map { it.name }
                        .sorted()
                        .toList()
                    for (name in apkNames) {
                        if (isIgnoredApkEntry(name)) continue
                        val ze = apkZf.getEntry(name)
                        if (name == BASELINE_PROF_ASSET) {
                            baselineProf =
                                extractToFile(apkZf, ze, workDir.resolve("baseline.prof"))
                            continue
                        }
                        if (name == BASELINE_PROFM_ASSET) {
                            baselineProfm =
                                extractToFile(apkZf, ze, workDir.resolve("baseline.profm"))
                            continue
                        }
                        if (name.startsWith("assets/") && ze.method == ZipEntry.STORED) {
                            uncompressedAssets.add(escapeGlob(name))
                        }
                        val targetPath = mapApkEntryToModulePath(name) ?: continue
                        streamEntry(apkZf, ze, zos, targetPath)
                    }
                }
            }
        }
        return StagedInputs(
            baseZip = baseZip,
            uncompressedAssetGlobs = uncompressedAssets.toList(),
            baselineProf = baselineProf,
            baselineProfm = baselineProfm,
        )
    }

    private fun copyProtoEntries(protoZf: ZipFile, zos: ZipOutputStream) {
        val names = protoZf.entries().asSequence()
            .filter { !it.isDirectory }
            .map { it.name }
            .sorted()
            .toList()
        for (name in names) {
            val dest = when {
                name == "AndroidManifest.xml" -> "manifest/AndroidManifest.xml"
                name == "resources.pb" -> "resources.pb"
                name.startsWith("res/") -> name
                else -> continue
            }
            streamEntry(protoZf, protoZf.getEntry(name), zos, dest)
        }
    }

    private fun isIgnoredApkEntry(name: String): Boolean {
        val isSigFile = name.startsWith("META-INF/") && (
            name.endsWith(".SF") ||
                name.endsWith(".RSA") ||
                name.endsWith(".EC") ||
                name.endsWith(".DSA")
            )
        return name == "AndroidManifest.xml" ||
            name == "resources.arsc" ||
            name.startsWith("res/") ||
            name == "META-INF/MANIFEST.MF" ||
            isSigFile
    }

    private fun mapApkEntryToModulePath(name: String): String? = when {
        name.startsWith("classes") && name.endsWith(".dex") -> "dex/$name"
        name.startsWith("lib/") -> name
        name.startsWith("assets/") -> name
        else -> "root/$name"
    }

    private fun buildBundleConfig(uncompressedAssetGlobs: List<String>): Config.BundleConfig {
        val splitsConfig = Config.SplitsConfig.newBuilder()
            .addSplitDimension(
                Config.SplitDimension.newBuilder()
                    .setValue(Config.SplitDimension.Value.ABI)
                    .setNegate(false),
            )
            .addSplitDimension(
                Config.SplitDimension.newBuilder()
                    .setValue(Config.SplitDimension.Value.SCREEN_DENSITY)
                    .setNegate(false),
            )
            .addSplitDimension(
                Config.SplitDimension.newBuilder()
                    .setValue(Config.SplitDimension.Value.LANGUAGE)
                    .setNegate(false),
            )
            .build()
        val optimizations = Config.Optimizations.newBuilder()
            .setSplitsConfig(splitsConfig)
            .setUncompressNativeLibraries(
                Config.UncompressNativeLibraries.newBuilder()
                    .setEnabled(true)
                    .setAlignment(
                        Config.UncompressNativeLibraries.PageAlignment.PAGE_ALIGNMENT_16K,
                    ),
            )
            .setUncompressDexFiles(Config.UncompressDexFiles.newBuilder().setEnabled(true))
            .build()
        val compression = Config.Compression.newBuilder()
            .addAllUncompressedGlob(uncompressedAssetGlobs)
            .build()
        return Config.BundleConfig.newBuilder()
            .setOptimizations(optimizations)
            .setCompression(compression)
            .build()
    }

    private fun signAab(unsignedAab: Path, cfg: CliConfig) {
        val keystorePath = requireNotNull(cfg.keystore)
        val ks = KeyStore.getInstance(keystorePath.toFile(), cfg.storePass.toCharArray())
        val privKey = ks.getKey(cfg.keyAlias, cfg.keyPass.toCharArray()) as PrivateKey
        val certs = ks.getCertificateChain(cfg.keyAlias).map { it as X509Certificate }

        Files.createDirectories(cfg.outAab.toAbsolutePath().parent)
        Files.deleteIfExists(cfg.outAab)
        AabFlinger(
            cfg.outAab.toFile(),
            cfg.keyAlias.uppercase(Locale.US),
            privKey,
            certs,
            cfg.minSdk,
        ).use { flinger ->
            flinger.writeZip(unsignedAab.toFile(), Deflater.DEFAULT_COMPRESSION)
        }
    }

    private fun extractToFile(zf: ZipFile, ze: ZipEntry, dest: Path): Path {
        zf.getInputStream(ze).use { input ->
            Files.newOutputStream(dest).use { output -> input.copyTo(output) }
        }
        return dest
    }

    private fun streamEntry(zf: ZipFile, ze: ZipEntry, zos: ZipOutputStream, destName: String) {
        val outEntry = ZipEntry(destName).apply { timeLocal = FIXED_ZIP_TIME }
        zos.putNextEntry(outEntry)
        zf.getInputStream(ze).use { it.copyTo(zos) }
        zos.closeEntry()
    }

    private fun writeStoredEntry(zos: ZipOutputStream, name: String, bytes: ByteArray) {
        val ze = ZipEntry(name).apply {
            timeLocal = FIXED_ZIP_TIME
            method = ZipEntry.STORED
            size = bytes.size.toLong()
            compressedSize = bytes.size.toLong()
            crc = CRC32().apply { update(bytes) }.value
        }
        zos.putNextEntry(ze)
        zos.write(bytes)
        zos.closeEntry()
    }

    private fun escapeGlob(path: String): String = buildString(path.length) {
        for (ch in path) {
            if (ch == '*' || ch == '?' || ch == '[' || ch == ']' || ch == '{' || ch == '}') {
                append('\\')
            }
            append(ch)
        }
    }

    private fun expandArgs(rawArgs: Array<String>): List<String> = buildList {
        for (arg in rawArgs) {
            if (arg.startsWith("@")) {
                Files.readAllLines(Path.of(arg.substring(1)), StandardCharsets.UTF_8)
                    .map { it.trim() }
                    .filter { it.isNotEmpty() }
                    .forEach(::add)
            } else {
                add(arg)
            }
        }
    }
}

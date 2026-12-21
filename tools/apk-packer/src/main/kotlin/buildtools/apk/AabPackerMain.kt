package buildtools.apk

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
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
import java.util.Locale
import java.util.TreeSet
import java.util.zip.Deflater
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

/**
 * Deterministic Android App Bundle (.aab) assembler built from a packed base APK and zero or more
 * packed feature split APKs:
 *  1. Converts AndroidManifest.xml, resources.arsc, and res/ to proto format via `aapt2 convert`
 *  2. Streams DEX, native libs, assets, and Java resources into base.zip and <split>.zip modules
 *  3. Promotes base assets/dexopt/baseline.prof{,m} into bundle metadata profiles
 *  4. Unions all ZIP_STORED `assets/` entries across base + feature splits into uncompressedGlob
 *  5. Builds & validates the .aab via bundletool (16 KB native libs + stored assets)
 *  6. Signs with AGP's AabFlinger when --keystore is supplied
 */
object AabPackerMain {
    private const val PROFILE_META_DIR = "com.android.tools.build.profiles"
    private const val BASELINE_PROF_ASSET = "assets/dexopt/baseline.prof"
    private const val BASELINE_PROFM_ASSET = "assets/dexopt/baseline.profm"
    private val SPLIT_NAME_RE = Regex("^[A-Za-z][A-Za-z0-9_]*$")

    private data class CliConfig(
        val inputApk: Path,
        val featureApks: Map<String, Path>,
        val aapt2Bin: Path,
        val outAab: Path,
        val minSdk: Int,
        val keystore: Path?,
        val storePass: String,
        val keyAlias: String,
        val keyPass: String,
    )

    private data class StagedModule(
        val moduleZip: Path,
        val baselineProf: Path?,
        val baselineProfm: Path?,
    )

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(rawArgs)
        val workDir = Files.createTempDirectory("aab-packer-")
        try {
            val uncompressedAssets = TreeSet<String>()
            val stagedBase = stageModule(
                moduleName = "base",
                inputApk = cfg.inputApk,
                isBase = true,
                aapt2Bin = cfg.aapt2Bin,
                workDir = workDir,
                uncompressedAssets = uncompressedAssets,
            )
            val modulePaths = ImmutableList.builder<Path>().add(stagedBase.moduleZip)
            for ((splitName, featureApk) in cfg.featureApks.toSortedMap()) {
                val stagedFeature = stageModule(
                    moduleName = splitName,
                    inputApk = featureApk,
                    isBase = false,
                    aapt2Bin = cfg.aapt2Bin,
                    workDir = workDir,
                    uncompressedAssets = uncompressedAssets,
                )
                modulePaths.add(stagedFeature.moduleZip)
            }

            val bundleConfig = buildBundleConfig(uncompressedAssets.toList())
            val willSign = cfg.keystore != null
            val targetBundle = if (willSign) workDir.resolve("unsigned.aab") else cfg.outAab
            Files.createDirectories(targetBundle.toAbsolutePath().parent)

            val builder = BuildBundleCommand.builder()
                .setOutputPath(targetBundle)
                .setOverwriteOutput(true)
                .setModulesPaths(modulePaths.build())
                .setBundleConfig(bundleConfig)
                .setUncompressedBundle(willSign)
            stagedBase.baselineProf?.let {
                builder.addMetadataFile(PROFILE_META_DIR, "baseline.prof", it)
            }
            stagedBase.baselineProfm?.let {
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

    private fun parseArgs(rawArgs: Array<String>): CliConfig {
        val parser = ArgParser.parse(rawArgs)
        val rawFeaturePairs = parser.keyPathPairs("--feature-apk")
        val featureApks = LinkedHashMap<String, Path>()
        for ((splitName, apkPath) in rawFeaturePairs) {
            require(
                splitName.isNotEmpty() &&
                    splitName != "base" &&
                    SPLIT_NAME_RE.matches(splitName),
            ) {
                "Invalid feature split name '$splitName' in --feature-apk"
            }
            require(featureApks.put(splitName, apkPath) == null) {
                "Duplicate --feature-apk for split '$splitName'"
            }
        }
        val cfg = CliConfig(
            inputApk = parser.requirePath("--apk"),
            featureApks = featureApks,
            aapt2Bin = parser.requirePath("--aapt2"),
            outAab = parser.requirePath("--out-aab"),
            minSdk = parser.int("--min-sdk", 29),
            keystore = parser.path("--keystore"),
            storePass = parser.string("--store-pass", "android"),
            keyAlias = parser.string("--key-alias", "androiddebugkey"),
            keyPass = parser.string("--key-pass", "android"),
        )
        parser.requireAllConsumed()
        return cfg
    }

    private fun stageModule(
        moduleName: String,
        inputApk: Path,
        isBase: Boolean,
        aapt2Bin: Path,
        workDir: Path,
        uncompressedAssets: TreeSet<String>,
    ): StagedModule {
        val stageDir = workDir.resolve("stage-$moduleName")
        Files.createDirectories(stageDir)
        val resApk = stageDir.resolve("res-only.apk")
        extractResourcesApk(inputApk, resApk)
        val protoApk = stageDir.resolve("proto-res.apk")
        convertResourcesToProto(aapt2Bin, resApk, protoApk)
        return assembleModule(
            moduleName = moduleName,
            inputApk = inputApk,
            protoApk = protoApk,
            isBase = isBase,
            workDir = workDir,
            stageDir = stageDir,
            uncompressedAssets = uncompressedAssets,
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
            ZipOutputStream(
                BufferedOutputStream(FileOutputStream(outResApk.toFile())),
                StandardCharsets.UTF_8,
            ).use { zos ->
                for (name in names) {
                    val ze = zf.getEntry(name)
                    val bytes = zf.getInputStream(ze).use { it.readAllBytes() }
                    BridgeSupport.writeZipEntry(zos, name, bytes, stored = true)
                }
            }
        }
    }

    private fun convertResourcesToProto(aapt2Bin: Path, inResApk: Path, outProtoApk: Path) {
        BridgeSupport.runProcessChecked(
            "aapt2 convert --output-format proto",
            aapt2Bin.toAbsolutePath().toString(),
            "convert",
            "--output-format",
            "proto",
            "-o",
            outProtoApk.toString(),
            inResApk.toString(),
        )
    }

    private fun assembleModule(
        moduleName: String,
        inputApk: Path,
        protoApk: Path,
        isBase: Boolean,
        workDir: Path,
        stageDir: Path,
        uncompressedAssets: TreeSet<String>,
    ): StagedModule {
        val moduleZip = workDir.resolve("$moduleName.zip")
        var baselineProf: Path? = null
        var baselineProfm: Path? = null

        ZipFile(protoApk.toFile()).use { protoZf ->
            ZipFile(inputApk.toFile()).use { apkZf ->
                ZipOutputStream(
                    BufferedOutputStream(FileOutputStream(moduleZip.toFile())),
                    StandardCharsets.UTF_8,
                ).use { zos ->
                    zos.setLevel(Deflater.NO_COMPRESSION)
                    val hasResourcesArsc = apkZf.getEntry("resources.arsc") != null
                    copyProtoEntries(protoZf, zos, includeResources = isBase || hasResourcesArsc)
                    val apkNames = apkZf.entries().asSequence()
                        .filter { !it.isDirectory }
                        .map { it.name }
                        .sorted()
                        .toList()
                    for (name in apkNames) {
                        if (isIgnoredApkEntry(name)) continue
                        val ze = apkZf.getEntry(name)
                        if (isBase && name == BASELINE_PROF_ASSET) {
                            baselineProf =
                                extractToFile(apkZf, ze, stageDir.resolve("baseline.prof"))
                            continue
                        }
                        if (isBase && name == BASELINE_PROFM_ASSET) {
                            baselineProfm =
                                extractToFile(apkZf, ze, stageDir.resolve("baseline.profm"))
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
        return StagedModule(
            moduleZip = moduleZip,
            baselineProf = baselineProf,
            baselineProfm = baselineProfm,
        )
    }

    private fun copyProtoEntries(
        protoZf: ZipFile,
        zos: ZipOutputStream,
        includeResources: Boolean,
    ) {
        val names = protoZf.entries().asSequence()
            .filter { !it.isDirectory }
            .map { it.name }
            .sorted()
            .toList()
        val hasResEntries = names.any { it.startsWith("res/") }
        for (name in names) {
            val ze = protoZf.getEntry(name)
            val includeResourcesPb = includeResources || (hasResEntries && ze.size > 0L)
            val dest = when {
                name == "AndroidManifest.xml" -> "manifest/AndroidManifest.xml"
                name == "resources.pb" && includeResourcesPb -> "resources.pb"
                name.startsWith("res/") -> name
                else -> continue
            }
            streamEntry(protoZf, ze, zos, dest)
        }
    }

    private fun isIgnoredApkEntry(name: String): Boolean = name == "AndroidManifest.xml" ||
        name == "resources.arsc" ||
        name.startsWith("res/") ||
        BridgeSupport.isApkSignatureEntry(name)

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
        val signing = BridgeSupport.loadSigningKey(
            keystorePath,
            cfg.storePass,
            cfg.keyAlias,
            cfg.keyPass,
        )

        Files.createDirectories(cfg.outAab.toAbsolutePath().parent)
        Files.deleteIfExists(cfg.outAab)
        AabFlinger(
            cfg.outAab.toFile(),
            cfg.keyAlias.uppercase(Locale.US),
            signing.privateKey,
            signing.certificates,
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
        val outEntry = ZipEntry(destName).apply { timeLocal = BridgeSupport.FIXED_ZIP_TIME }
        zos.putNextEntry(outEntry)
        zf.getInputStream(ze).use { it.copyTo(zos) }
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
}

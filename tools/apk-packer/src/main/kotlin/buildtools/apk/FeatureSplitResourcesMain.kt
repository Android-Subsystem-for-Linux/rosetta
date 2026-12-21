package buildtools.apk

import buildtools.common.ArgParser
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption

/**
 * Compiles and links feature-split Android resources once against a base APK, emitting both the
 * linked resource APK (`AndroidManifest.xml` + `resources.arsc` + `res/`) and its compiled `R.jar`
 * so closed-world R8 `--feature` optimization and split APK packing consume identical resource IDs.
 */
object FeatureSplitResourcesMain {
    private val SPLIT_NAME_RE = Regex("^[A-Za-z][A-Za-z0-9_]*$")

    private data class CliConfig(
        val splitName: String,
        val baseApk: Path,
        val androidJar: Path,
        val aapt2Bin: Path,
        val minSdk: Int,
        val targetSdk: Int,
        val titleResource: String,
        val manifestComponentsFile: Path?,
        val resourcePackage: String,
        val resourcePackageId: Int,
        val resourceFiles: Map<String, Path>,
        val outLinkedApk: Path,
        val outRJar: Path,
    )

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(rawArgs)
        val workDir = Files.createTempDirectory("feature-split-resources-")
        try {
            val badging = ApkZipSupport.runProcessCapture(
                "aapt2 dump badging",
                workDir.resolve("badging.err"),
                cfg.aapt2Bin.toAbsolutePath().toString(),
                "dump",
                "badging",
                cfg.baseApk.toAbsolutePath().toString(),
            )
            val baseMeta = FeatureSplitPackerMain.parseBaseApkMetadata(badging)
            val componentsXml = cfg.manifestComponentsFile?.let {
                Files.readString(it, StandardCharsets.UTF_8).trim()
            }.orEmpty()
            val manifestXmlPath = workDir.resolve("AndroidManifest.xml")
            Files.writeString(
                manifestXmlPath,
                FeatureSplitPackerMain.buildFeatureManifestXml(
                    meta = baseMeta,
                    splitName = cfg.splitName,
                    minSdk = cfg.minSdk,
                    targetSdk = cfg.targetSdk,
                    titleResource = cfg.titleResource,
                    hasCode = true,
                    componentsXml = componentsXml,
                ),
                StandardCharsets.UTF_8,
            )

            val compiledResZip = FeatureSplitResources.compile(
                cfg.aapt2Bin,
                cfg.resourceFiles,
                workDir,
            )
            val rJavaDir = workDir.resolve("r-java")
            val linkedApk = workDir.resolve("linked.apk")
            FeatureSplitResources.link(
                aapt2Bin = cfg.aapt2Bin,
                baseApk = cfg.baseApk,
                androidJar = cfg.androidJar,
                manifestXml = manifestXmlPath,
                minSdk = cfg.minSdk,
                targetSdk = cfg.targetSdk,
                resourcePackage = cfg.resourcePackage,
                resourcePackageId = cfg.resourcePackageId,
                compiledResZip = compiledResZip,
                rJavaDir = rJavaDir,
                linkedApk = linkedApk,
            )
            val rJar = FeatureSplitResources.compileGeneratedRJar(cfg.splitName, rJavaDir, workDir)

            Files.createDirectories(cfg.outLinkedApk.toAbsolutePath().parent)
            Files.copy(linkedApk, cfg.outLinkedApk, StandardCopyOption.REPLACE_EXISTING)
            Files.createDirectories(cfg.outRJar.toAbsolutePath().parent)
            Files.copy(rJar, cfg.outRJar, StandardCopyOption.REPLACE_EXISTING)
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private fun parseArgs(rawArgs: Array<String>): CliConfig {
        val parser = ArgParser.parse(rawArgs)
        val splitName = parser.string("--split-name", "")
        require(splitName.isNotEmpty() && splitName != "base" && SPLIT_NAME_RE.matches(splitName)) {
            "Invalid --split-name '$splitName': must match ${SPLIT_NAME_RE.pattern} and not be 'base'"
        }
        val titleResource = parser.string("--title-resource", "")
        require(titleResource.isNotEmpty()) { "Missing --title-resource" }
        val resourcePackage = parser.string("--resource-package", "")
        require(resourcePackage.isNotEmpty()) { "Missing --resource-package" }
        val resourceFiles = parser.keyPaths("--resource-file")
        require(resourceFiles.isNotEmpty()) { "Missing --resource-file" }

        val cfg = CliConfig(
            splitName = splitName,
            baseApk = parser.requirePath("--base-apk"),
            androidJar = parser.requirePath("--android-jar"),
            aapt2Bin = parser.requirePath("--aapt2"),
            minSdk = parser.int("--min-sdk", 29),
            targetSdk = parser.int("--target-sdk", 37),
            titleResource = titleResource,
            manifestComponentsFile = parser.path("--manifest-components-file"),
            resourcePackage = resourcePackage,
            resourcePackageId = FeatureSplitResources.parsePackageId(
                parser.string("--resource-package-id", "0x80"),
            ),
            resourceFiles = resourceFiles,
            outLinkedApk = parser.requirePath("--out-linked-apk"),
            outRJar = parser.requirePath("--out-r-jar"),
        )
        parser.requireAllConsumed()
        return cfg
    }
}

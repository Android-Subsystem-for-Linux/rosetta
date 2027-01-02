package buildtools.hilt

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import java.io.BufferedOutputStream
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.zip.ZipOutputStream

/**
 * Pure-JVM Split APK Hilt bridge generator (zero Gradle/AGP/Hilt-plugin runtime).
 *
 * Scans a Split module's `hilt_aggregated_deps` metadata and Base `@EntryPoint` bridges (via
 * `--bridge-annotation` auto-discovery on `--base-jar` and/or explicit `--base-entry-point`),
 * then generates a root `@Singleton @jakarta.inject.Singleton @Component` + pruned `@Subcomponent`
 * tree plus a stateless SPI contributor implementation and
 * `META-INF/services/<contributor-interface>` resource JAR.
 */
object HiltFeatureBridgeMain {
    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val parser = ArgParser.parse(rawArgs)
        val inputJars = parser.files("--input-jar")
        val baseJars = parser.files("--base-jar")
        val classpathJars = parser.files("--classpath-jar")
        val bridgeAnnotations = parser.strings("--bridge-annotation")
        val baseEntryPoints = parser.strings("--base-entry-point")
        val packageName = requireNonBlank(parser.string("--package", ""), "--package")
        val bridgeName = requireNonBlank(parser.string("--name", ""), "--name")
        val contributorInterface = requireNonBlank(
            parser.string("--contributor-interface", ""),
            "--contributor-interface",
        )
        val contextClass = requireNonBlank(parser.string("--context-class", ""), "--context-class")
        val viewModelContextClass = requireNonBlank(
            parser.string("--viewmodel-context-class", ""),
            "--viewmodel-context-class",
        )
        val outSrcJar = parser.requirePath("--out-srcjar")
        val outServiceJar = parser.path("--out-service-jar")
        parser.requireAllConsumed()

        val workDir = Files.createTempDirectory("hilt-feature-bridge-")
        try {
            val contributorFqcn = ClasspathIndex(inputJars + baseJars + classpathJars).use { cp ->
                val model = FeatureBridgeScanner.scan(
                    inputJars = inputJars,
                    baseJars = baseJars,
                    classpath = cp,
                    baseEntryPointFqcns = baseEntryPoints,
                    bridgeAnnotationFqcns = bridgeAnnotations,
                    packageName = packageName,
                    bridgeName = bridgeName,
                    contributorInterfaceFqcn = contributorInterface,
                    contextClassFqcn = contextClass,
                    viewModelContextClassFqcn = viewModelContextClass,
                )
                val componentFiles = FeatureComponentCodegen.generate(model)
                val contributorFile = FeatureContributorCodegen.generate(model)
                for (javaFile in componentFiles + contributorFile) {
                    javaFile.writeTo(workDir)
                }
                FeatureContributorCodegen.contributorClassName(model).canonicalName()
            }

            BridgeSupport.zipDeterministic(workDir, outSrcJar)
            if (outServiceJar != null) {
                writeServiceJar(outServiceJar, contributorInterface, contributorFqcn)
            }
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private fun requireNonBlank(value: String, flag: String): String {
        require(value.isNotBlank()) { "Missing required flag $flag" }
        return value
    }

    private fun writeServiceJar(
        outJar: Path,
        serviceInterfaceFqcn: String,
        implementationFqcn: String,
    ) {
        Files.createDirectories(outJar.toAbsolutePath().parent)
        val entryPath = "META-INF/services/$serviceInterfaceFqcn"
        val payload = "$implementationFqcn\n".toByteArray(StandardCharsets.UTF_8)
        ZipOutputStream(
            BufferedOutputStream(FileOutputStream(outJar.toFile())),
            StandardCharsets.UTF_8,
        ).use { zos ->
            BridgeSupport.writeZipEntry(zos, entryPath, payload, stored = false)
        }
    }
}

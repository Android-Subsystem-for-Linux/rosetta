package buildtools.hilt

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import java.io.BufferedOutputStream
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.zip.ZipOutputStream
import org.slf4j.LoggerFactory

/**
 * Pure-JVM Split APK Hilt bridge generator (zero Gradle runtime).
 *
 * Scans a Split module's `hilt_aggregated_deps` metadata and base `@EntryPoint` interfaces via
 * ASM, then generates a single root `@Singleton @Component` + pruned `@Subcomponent` tree plus a
 * lifecycle-bound SPI contributor implementation and `META-INF/services/<contributor-interface>`
 * resource JAR.
 */
object HiltFeatureBridgeMain {
    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val parser = ArgParser.parse(rawArgs)
        val inputJars = parser.files("--input-jar")
        val classpathJars = parser.files("--classpath-jar")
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

        val logger = LoggerFactory.getLogger(HiltFeatureBridgeMain::class.java)
        val workDir = Files.createTempDirectory("hilt-feature-bridge-")
        try {
            val contributorFqcn = ClasspathIndex(inputJars + classpathJars).use { classpath ->
                val model = FeatureBridgeScanner.scan(
                    logger = logger,
                    inputJars = inputJars,
                    classpath = classpath,
                    baseEntryPointFqcns = baseEntryPoints,
                    packageName = packageName,
                    bridgeName = bridgeName,
                    contributorInterfaceFqcn = contributorInterface,
                    contextClassFqcn = contextClass,
                    viewModelContextClassFqcn = viewModelContextClass,
                )
                val componentFiles = FeatureComponentCodegen.generate(model, classpath)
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

package buildtools.lint

import buildtools.common.ArgParser
import java.io.IOException
import java.lang.module.ModuleFinder
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import kotlin.system.exitProcess
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/**
 * Projects Bazel Kotlin analysis targets into an isolated JPS project, runs Qodana JVM Community
 * offline (`--air-gapped`), validates zero sanity errors, and fails on any SARIF finding.
 */
object QodanaBridgeMain {
    @Serializable
    internal data class Manifest(
        val qodanaHome: String,
        val qodanaYaml: String,
        val languageVersion: String,
        val jvmTarget: String,
        val modules: List<ModuleSpec>,
    )

    @Serializable
    internal data class ModuleSpec(
        val id: String,
        val isTest: Boolean,
        val srcs: List<String>,
        val classpath: List<String>,
        val friends: List<String>,
        val selfJars: List<String>,
        val plugins: List<String>,
        val pluginOptions: List<String>,
    )

    internal data class SarifSummary(
        val findings: List<String>,
        val sanityErrors: List<String>,
        val configProfile: String?,
    )

    internal data class IdeLayout(val launcher: Path, val kotlinLibDir: Path)

    private val json = Json { ignoreUnknownKeys = true }

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val parser = ArgParser.parse(rawArgs)
        val manifestPath = parser.requirePath("--manifest", absolute = true)
        parser.requireAllConsumed()

        val manifest = json.decodeFromString<Manifest>(
            Files.readString(manifestPath, StandardCharsets.UTF_8),
        )
        val layout = resolveIdeLayout(Path.of(manifest.qodanaHome).toAbsolutePath())
        val jdkHome = Path.of(System.getProperty("java.home")).toAbsolutePath()
        val workRoot = createShortWorkDir()
        val exitCode = try {
            val projDir = Files.createDirectories(workRoot.resolve("p"))
            val cacheDir = Files.createDirectories(workRoot.resolve("c"))
            val resultsDir = Files.createDirectories(workRoot.resolve("r"))
            materializeJpsProject(projDir, manifest, layout.kotlinLibDir)

            val cfgDir = Files.createDirectories(cacheDir.resolve("cfg"))
            Files.writeString(
                Files.createDirectories(cfgDir.resolve("options")).resolve("jdk.table.xml"),
                renderJdkTableXml(jdkHome),
                StandardCharsets.UTF_8,
            )
            val vmOptions = cacheDir.resolve("qodana.vmoptions")
            Files.writeString(
                vmOptions,
                renderVmOptions(
                    cfgDir = cfgDir,
                    sysDir = Files.createDirectories(cacheDir.resolve("sys")),
                    logDir = Files.createDirectories(cacheDir.resolve("log")),
                    pluginsDir = Files.createDirectories(cacheDir.resolve("plg")),
                ),
                StandardCharsets.UTF_8,
            )
            runQodana(layout.launcher, projDir, resultsDir, vmOptions)
        } finally {
            workRoot.toFile().deleteRecursively()
        }
        exitProcess(exitCode)
    }

    private fun runQodana(launcher: Path, projDir: Path, resultsDir: Path, vmOptions: Path): Int {
        val proc = ProcessBuilder(
            launcher.toString(),
            "qodana",
            "--air-gapped",
            "--run-promo",
            "false",
            "--config",
            "qodana.yaml",
            projDir.toString(),
            resultsDir.toString(),
        ).apply {
            environment()["IDEA_VM_OPTIONS"] = vmOptions.toString()
            redirectErrorStream(true)
        }.start()
        val output = proc.inputStream.bufferedReader(StandardCharsets.UTF_8).readText()
        val rc = proc.waitFor()

        val sarifPath = resultsDir.resolve("qodana.sarif.json")
        copyReportToUndeclaredOutputs(sarifPath)
        if (rc != 0 || !Files.isRegularFile(sarifPath)) {
            System.err.println(output)
            val sarifExists = Files.isRegularFile(sarifPath)
            System.err.println("Qodana failed (rc=$rc, sarifExists=$sarifExists).")
            return 1
        }
        val summary = parseSarif(Files.readString(sarifPath, StandardCharsets.UTF_8))
        if (summary.configProfile == "absent") {
            System.err.println("Qodana failed to load qodana.yaml (configProfile=absent).")
            return 1
        }
        summary.sanityErrors.forEach { System.err.println("e: [SANITY] $it") }
        summary.findings.forEach { System.err.println("e: $it") }
        if (summary.sanityErrors.isNotEmpty() || summary.findings.isNotEmpty()) {
            System.err.println(
                "Qodana inspection failed: ${summary.findings.size} finding(s), " +
                    "${summary.sanityErrors.size} sanity error(s).",
            )
            return 1
        }
        return 0
    }

    internal fun resolveIdeLayout(qodanaHome: Path): IdeLayout {
        val macContents = qodanaHome.resolve("IntelliJ IDEA.app/Contents")
        if (Files.isDirectory(macContents)) {
            return IdeLayout(
                launcher = macContents.resolve("MacOS/idea"),
                kotlinLibDir = macContents.resolve("plugins/Kotlin/kotlinc/lib"),
            )
        }
        val root = if (Files.isDirectory(qodanaHome.resolve("plugins/Kotlin"))) {
            qodanaHome
        } else {
            Files.list(qodanaHome).use { entries ->
                entries.filter { Files.isDirectory(it.resolve("plugins/Kotlin")) }
                    .findFirst()
                    .orElseThrow {
                        IllegalStateException("Cannot locate Qodana IDE root under $qodanaHome")
                    }
            }
        }
        val isWindows = System.getProperty("os.name").lowercase().contains("win")
        val launcher = when {
            isWindows -> root.resolve("bin/idea64.exe")
            Files.isExecutable(root.resolve("bin/idea")) -> root.resolve("bin/idea")
            else -> root.resolve("bin/idea.sh")
        }
        return IdeLayout(
            launcher = launcher,
            kotlinLibDir = root.resolve("plugins/Kotlin/kotlinc/lib"),
        )
    }

    internal fun materializeJpsProject(projDir: Path, manifest: Manifest, kotlinLibDir: Path) {
        val ideaDir = Files.createDirectories(projDir.resolve(".idea"))
        Files.copy(
            Path.of(manifest.qodanaYaml).toAbsolutePath(),
            projDir.resolve("qodana.yaml"),
            StandardCopyOption.REPLACE_EXISTING,
        )
        Files.writeString(
            ideaDir.resolve("misc.xml"),
            renderMiscXml(manifest.jvmTarget),
            StandardCharsets.UTF_8,
        )
        Files.writeString(
            ideaDir.resolve("kotlinc.xml"),
            renderKotlincXml(manifest.languageVersion, manifest.jvmTarget),
            StandardCharsets.UTF_8,
        )

        val jarToModuleId = HashMap<Path, String>()
        for (mod in manifest.modules) {
            if (mod.srcs.isEmpty()) continue
            for (rawJar in mod.selfJars) {
                jarToModuleId[Path.of(rawJar).toAbsolutePath().normalize()] = mod.id
            }
        }

        val moduleEntries = ArrayList<String>(manifest.modules.size)
        for (mod in manifest.modules) {
            if (mod.srcs.isEmpty()) continue
            val modRootPrefix = "m/${mod.id}"
            val srcRoots = LinkedHashSet<String>()
            for (rel in mod.srcs) {
                val srcFile = Path.of(rel).toAbsolutePath()
                val normRel = rel.replace('\\', '/')
                val dstFile = projDir.resolve(modRootPrefix).resolve(normRel)
                Files.createDirectories(dstFile.parent)
                linkOrCopy(srcFile, dstFile)
                srcRoots += "$modRootPrefix/${detectSourceRoot(normRel)}"
            }
            val imlName = "${mod.id}.iml"
            Files.writeString(
                projDir.resolve(imlName),
                renderImlXml(
                    mod,
                    srcRoots,
                    manifest.languageVersion,
                    manifest.jvmTarget,
                    kotlinLibDir,
                    jarToModuleId,
                ),
                StandardCharsets.UTF_8,
            )
            moduleEntries +=
                """      <module fileurl="file://${'$'}PROJECT_DIR$/${escapeXml(imlName)}" """ +
                """filepath="${'$'}PROJECT_DIR$/${escapeXml(imlName)}" />"""
        }

        Files.writeString(
            ideaDir.resolve("modules.xml"),
            buildString {
                appendLine("""<?xml version="1.0" encoding="UTF-8"?>""")
                appendLine("""<project version="4">""")
                appendLine("""  <component name="ProjectModuleManager">""")
                appendLine("""    <modules>""")
                moduleEntries.forEach(::appendLine)
                appendLine("""    </modules>""")
                appendLine("""  </component>""")
                appendLine("""</project>""")
            },
            StandardCharsets.UTF_8,
        )
    }

    internal fun renderImlXml(
        mod: ModuleSpec,
        srcRoots: Set<String>,
        languageVersion: String,
        jvmTarget: String,
        kotlinLibDir: Path,
        jarToModuleId: Map<Path, String> = emptyMap(),
    ): String {
        val selfSet = mod.selfJars.map { Path.of(it).toAbsolutePath().normalize() }.toHashSet()
        val seenJars = LinkedHashSet<Path>()
        val bundledPlugins = mapBundledPlugins(mod.plugins, kotlinLibDir)
        val friendJars = mod.friends
            .map { Path.of(it).toAbsolutePath().normalize() }
            .filter { it !in selfSet }
            .distinct()
        val friendModuleIds = friendJars
            .mapNotNull { jarToModuleId[it] }
            .filter { it != mod.id }
            .distinct()
            .sorted()

        return buildString {
            appendLine("""<?xml version="1.0" encoding="UTF-8"?>""")
            appendLine("""<module type="JAVA_MODULE" version="4">""")
            append(
                renderKotlinFacetXml(
                    languageVersion = languageVersion,
                    jvmTarget = jvmTarget,
                    bundledPlugins = bundledPlugins,
                    pluginOptions = mod.pluginOptions,
                    friendJars = friendJars,
                    friendModuleIds = friendModuleIds,
                ),
            )
            appendLine(
                """  <component name="NewModuleRootManager" inherit-compiler-output="true">""",
            )
            appendLine("""    <exclude-output />""")
            for (sr in srcRoots.sorted()) {
                val isTest = mod.isTest || "/test/" in sr || "/androidTest/" in sr
                appendLine("""    <content url="file://${'$'}MODULE_DIR$/${escapeXml(sr)}">""")
                appendLine(
                    """      <sourceFolder url="file://${'$'}MODULE_DIR$/${escapeXml(sr)}" """ +
                        """isTestSource="$isTest" />""",
                )
                appendLine("""    </content>""")
            }
            appendLine("""    <orderEntry type="inheritedJdk" />""")
            appendLine("""    <orderEntry type="sourceFolder" forTests="false" />""")
            for (friendId in friendModuleIds) {
                appendLine(
                    """    <orderEntry type="module" module-name="${escapeXml(friendId)}" />""",
                )
            }
            for (rawJar in mod.classpath) {
                val jar = Path.of(rawJar).toAbsolutePath().normalize()
                if (jar in selfSet || !seenJars.add(jar)) continue
                appendLine("""    <orderEntry type="module-library"><library><CLASSES>""")
                appendLine("""      <root url="jar://${escapeXml(toSlashPath(jar))}!/" />""")
                appendLine("""    </CLASSES><JAVADOC /><SOURCES /></library></orderEntry>""")
            }
            appendLine("""  </component>""")
            appendLine("""</module>""")
        }
    }

    private fun renderKotlinFacetXml(
        languageVersion: String,
        jvmTarget: String,
        bundledPlugins: List<Path>,
        pluginOptions: List<String>,
        friendJars: List<Path>,
        friendModuleIds: List<String>,
    ): String = buildString {
        appendLine("""  <component name="FacetManager">""")
        appendLine("""    <facet type="kotlin-language" name="Kotlin">""")
        appendLine(
            """      <configuration version="5" platform="JVM $jvmTarget" """ +
                """allPlatforms="JVM [$jvmTarget]" useProjectSettings="false">""",
        )
        if (friendModuleIds.isNotEmpty()) {
            appendLine("""        <additionalVisibleModuleNames>""")
            for (friendId in friendModuleIds) {
                appendLine("""          <friend>${escapeXml(friendId)}</friend>""")
            }
            appendLine("""        </additionalVisibleModuleNames>""")
        }
        val extraArgsList = buildList {
            for (p in bundledPlugins) add("-Xplugin=${toSlashPath(p)}")
            if (friendJars.isNotEmpty()) {
                add("-Xfriend-paths=${friendJars.joinToString(",", transform = ::toSlashPath)}")
            }
        }
        if (extraArgsList.isNotEmpty()) {
            appendLine("""        <compilerSettings>""")
            appendLine(
                """          <option name="additionalArguments" value="${escapeXml(
                    extraArgsList.joinToString(" "),
                )}" />""",
            )
            appendLine("""        </compilerSettings>""")
        }
        appendLine("""        <compilerArguments>""")
        appendLine("""          <stringArguments>""")
        appendLine("""            <stringArg name="jvmTarget" arg="$jvmTarget" />""")
        appendLine("""            <stringArg name="apiVersion" arg="$languageVersion" />""")
        appendLine("""            <stringArg name="languageVersion" arg="$languageVersion" />""")
        appendLine("""          </stringArguments>""")
        if (bundledPlugins.isNotEmpty() || pluginOptions.isNotEmpty()) {
            appendLine("""          <arrayArguments>""")
            if (bundledPlugins.isNotEmpty()) {
                appendLine("""            <arrayArg name="pluginClasspaths"><args>""")
                for (p in bundledPlugins) {
                    appendLine("""              <arg>${escapeXml(toSlashPath(p))}</arg>""")
                }
                appendLine("""            </args></arrayArg>""")
            }
            if (pluginOptions.isNotEmpty()) {
                appendLine("""            <arrayArg name="pluginOptions"><args>""")
                for (opt in pluginOptions) {
                    appendLine("""              <arg>${escapeXml(opt)}</arg>""")
                }
                appendLine("""            </args></arrayArg>""")
            }
            appendLine("""          </arrayArguments>""")
        }
        appendLine("""        </compilerArguments>""")
        appendLine("""      </configuration>""")
        appendLine("""    </facet>""")
        appendLine("""  </component>""")
    }

    internal fun parseSarif(rawJson: String): SarifSummary {
        val root = json.parseToJsonElement(rawJson).jsonObject
        val runs = root["runs"]?.jsonArray.orEmpty()
        val findings = ArrayList<String>()
        val sanityErrors = ArrayList<String>()
        var configProfile: String? = null
        for (runEl in runs) {
            val run = runEl.jsonObject
            for (resEl in run["results"]?.jsonArray.orEmpty()) {
                findings += formatSarifResult(resEl.jsonObject)
            }
            val props = run["properties"]?.jsonObject
            props?.get("configProfile")?.jsonPrimitive?.content?.let { configProfile = it }
            for (sanEl in props?.get("qodana.sanity.results")?.jsonArray.orEmpty()) {
                sanityErrors += formatSarifResult(sanEl.jsonObject)
            }
        }
        return SarifSummary(findings.sorted(), sanityErrors.sorted(), configProfile)
    }

    private fun toSlashPath(path: Path): String = path.toString().replace('\\', '/')

    internal fun detectSourceRoot(normRel: String): String {
        val parts = normRel.split('/')
        for (i in 0 until parts.size - 2) {
            if (parts[i] == "src" && (parts[i + 2] == "kotlin" || parts[i + 2] == "java")) {
                return parts.subList(0, i + 3).joinToString("/")
            }
        }
        return normRel.substringBeforeLast('/', "")
    }

    private fun formatSarifResult(obj: JsonObject): String {
        val ruleId = obj["ruleId"]?.jsonPrimitive?.content ?: "unknown"
        val msg = obj["message"]?.jsonObject?.get("text")?.jsonPrimitive?.content ?: ""
        val phys = obj["locations"]?.jsonArray?.firstOrNull()?.jsonObject
            ?.get("physicalLocation")?.jsonObject
        val rawUri = phys?.get("artifactLocation")?.jsonObject?.get("uri")?.jsonPrimitive?.content
            ?: "<unknown>"
        val uri = stripModuleStagePrefix(rawUri)
        val line = phys?.get("region")?.jsonObject?.get("startLine")?.jsonPrimitive?.intOrNull ?: 0
        return "$uri:$line: [$ruleId] $msg"
    }

    internal fun stripModuleStagePrefix(uri: String): String {
        if (!uri.startsWith("m/")) return uri
        val secondSlash = uri.indexOf('/', startIndex = 2)
        return if (secondSlash > 0) uri.substring(secondSlash + 1) else uri
    }

    private fun mapBundledPlugins(plugins: List<String>, kotlinLibDir: Path): List<Path> {
        val out = LinkedHashSet<Path>()
        for (raw in plugins) {
            val lower = Path.of(raw).fileName.toString().lowercase()
            val jarName = when {
                "compose" in lower -> "compose-compiler-plugin.jar"
                "parcelize" in lower -> "parcelize-compiler.jar"
                "serialization" in lower -> "kotlinx-serialization-compiler-plugin.jar"
                else -> continue
            }
            out.add(kotlinLibDir.resolve(jarName))
        }
        return out.toList()
    }

    private fun renderMiscXml(jvmTarget: String): String = buildString {
        appendLine("""<?xml version="1.0" encoding="UTF-8"?>""")
        appendLine("""<project version="4">""")
        appendLine(
            """  <component name="ProjectRootManager" version="2" """ +
                """languageLevel="JDK_$jvmTarget" project-jdk-name="bazel-jdk" """ +
                """project-jdk-type="JavaSDK">""",
        )
        appendLine("""    <output url="file://${'$'}PROJECT_DIR$/out" />""")
        appendLine("""  </component>""")
        appendLine("""</project>""")
    }

    private fun renderKotlincXml(languageVersion: String, jvmTarget: String): String =
        """<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="KotlinCommonCompilerArguments">
    <option name="apiVersion" value="$languageVersion" />
    <option name="languageVersion" value="$languageVersion" />
  </component>
  <component name="Kotlin2JvmCompilerArguments">
    <option name="jvmTarget" value="$jvmTarget" />
  </component>
</project>
"""

    private fun renderJdkTableXml(jdkHome: Path): String {
        val jdkSlash = escapeXml(toSlashPath(jdkHome))
        val roots = ModuleFinder.ofSystem().findAll()
            .map { it.descriptor().name() }
            .sorted()
            .map { mod -> """      <root url="jrt://$jdkSlash!/$mod" type="simple" />""" }
        return buildString {
            appendLine("""<application><component name="ProjectJdkTable"><jdk version="2">""")
            appendLine("""  <name value="bazel-jdk" /><type value="JavaSDK" />""")
            appendLine("""  <homePath value="$jdkSlash" />""")
            appendLine("""  <roots><classPath><root type="composite">""")
            roots.forEach(::appendLine)
            appendLine(
                """  </root></classPath><sourcePath><root type="composite" /></sourcePath>""",
            )
            appendLine("""  </roots>""")
            appendLine("""  <additional />""")
            appendLine("""</jdk></component></application>""")
        }
    }

    private fun renderVmOptions(
        cfgDir: Path,
        sysDir: Path,
        logDir: Path,
        pluginsDir: Path,
    ): String = listOf(
        "-Xms512m",
        "-Xmx3072m",
        "-Didea.config.path=${toSlashPath(cfgDir)}",
        "-Didea.system.path=${toSlashPath(sysDir)}",
        "-Didea.log.path=${toSlashPath(logDir)}",
        "-Didea.plugins.path=${toSlashPath(pluginsDir)}",
        "-Didea.headless.enable.statistics=false",
        "-Didea.suppress.statistics.report=true",
        "-Dide.no.platform.update=true",
        "-Dintellij.plugins.custom.built.in.repository.url=",
        "-Didea.kotlin.plugin.use.k2=true",
    ).joinToString("\n", postfix = "\n")

    private fun linkOrCopy(src: Path, dst: Path) {
        if (Files.exists(dst)) return
        try {
            Files.createLink(dst, src)
        } catch (_: IOException) {
            Files.copy(src, dst)
        } catch (_: UnsupportedOperationException) {
            Files.copy(src, dst)
        }
    }

    private fun createShortWorkDir(): Path {
        val base = System.getenv("TEST_TMPDIR")?.takeIf { it.isNotBlank() }?.let(Path::of)
        return if (base != null) {
            Files.createDirectories(base)
            Files.createTempDirectory(base, "q-")
        } else {
            Files.createTempDirectory("q-")
        }
    }

    private fun copyReportToUndeclaredOutputs(sarifPath: Path) {
        val outDir = System.getenv("TEST_UNDECLARED_OUTPUTS_DIR")?.takeIf { it.isNotBlank() }
            ?: return
        if (!Files.isRegularFile(sarifPath)) return
        val dst = Path.of(outDir).resolve("qodana.sarif.json")
        Files.createDirectories(dst.parent)
        Files.copy(sarifPath, dst, StandardCopyOption.REPLACE_EXISTING)
    }

    private fun escapeXml(s: String): String =
        s.replace("&", "&amp;").replace("\"", "&quot;").replace("<", "&lt;").replace(">", "&gt;")
}

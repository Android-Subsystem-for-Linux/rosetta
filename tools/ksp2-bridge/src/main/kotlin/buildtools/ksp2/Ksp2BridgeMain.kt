package buildtools.ksp2

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import com.google.devtools.ksp.impl.KotlinSymbolProcessing
import com.google.devtools.ksp.processing.KSPJvmConfig
import com.google.devtools.ksp.processing.KspGradleLogger
import com.google.devtools.ksp.processing.SymbolProcessorProvider
import java.io.BufferedReader
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.InputStream
import java.io.InputStreamReader
import java.io.PrintStream
import java.net.URLClassLoader
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.ServiceLoader
import java.util.zip.ZipInputStream
import kotlin.system.exitProcess
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * Hermetic KSP2 runner supporting multi-round processing, declared extra outputs (e.g. manifest.out),
 * single-shot execution, and Bazel JSON Persistent Worker mode (--persistent_worker).
 */
object Ksp2BridgeMain {
    @JvmStatic
    fun main(rawArgs: Array<String>) {
        if (rawArgs.size == 1 && rawArgs[0] == "--persistent_worker") {
            try {
                runWorkerLoop(System.`in`, System.out)
            } catch (e: VirtualMachineError) {
                try {
                    e.printStackTrace(System.err)
                } catch (_: Throwable) {
                    // Best-effort diagnostics before terminating the unhealthy JVM.
                }
                exitProcess(1)
            }
            exitProcess(0)
        }
        runOnce(BridgeSupport.expandArgs(rawArgs))
        // KSP2 Analysis API spawns a non-daemon IntelliJ pooled thread with a 60s idle timeout.
        exitProcess(0)
    }

    internal fun runWorkerLoop(
        input: InputStream,
        realOut: PrintStream,
        handler: (List<String>) -> Unit = ::runOnce,
    ) {
        val reader = BufferedReader(InputStreamReader(input, StandardCharsets.UTF_8))
        while (true) {
            val line = reader.readLine()?.trim() ?: break
            if (line.isEmpty()) continue
            val req = Json.parseToJsonElement(line).jsonObject
            val requestId = req["requestId"]?.jsonPrimitive?.intOrNull ?: 0
            val reqArgs = req["arguments"]?.jsonArray?.map { it.jsonPrimitive.content }.orEmpty()
            val captured = ByteArrayOutputStream()
            val captureStream = PrintStream(captured, true, StandardCharsets.UTF_8)
            var exitCode = 0
            val prevOut = System.out
            val prevErr = System.err
            System.setOut(captureStream)
            System.setErr(captureStream)
            try {
                handler(BridgeSupport.expandArgs(reqArgs))
            } catch (e: VirtualMachineError) {
                // Let OOM / JVM-level failures terminate the worker so Bazel restarts a clean JVM.
                throw e
            } catch (t: Throwable) {
                captureStream.print(t.stackTraceToString())
                exitCode = 1
            } finally {
                captureStream.flush()
                System.setOut(prevOut)
                System.setErr(prevErr)
            }
            val output = captured.toString(StandardCharsets.UTF_8)
            val resp = buildJsonObject {
                put("exitCode", exitCode)
                put("output", output)
                if (requestId != 0) put("requestId", requestId)
            }
            realOut.println(resp.toString())
            realOut.flush()
        }
    }

    private fun runOnce(args: List<String>) {
        val cfg = parseCliArgs(args)
        val workDir = Files.createTempDirectory("ksp2-bridge-")
        try {
            val ktSrcRoot = Files.createDirectories(workDir.resolve("src_kt"))
            val javaSrcRoot = Files.createDirectories(workDir.resolve("src_java"))
            stageSources(cfg.srcFiles, cfg.srcJars, ktSrcRoot, javaSrcRoot)

            val outBase = Files.createDirectories(workDir.resolve("out"))
            val ktOut = Files.createDirectories(outBase.resolve("kotlin"))
            val javaOut = Files.createDirectories(outBase.resolve("java"))
            val resOut = Files.createDirectories(outBase.resolve("resources"))
            val clsOut = Files.createDirectories(outBase.resolve("classes"))
            val cacheDir = Files.createDirectories(workDir.resolve("caches"))

            val kspConfig = KSPJvmConfig.Builder().apply {
                moduleName = cfg.moduleName
                jvmTarget = cfg.jvmTarget
                languageVersion = cfg.languageVersion
                apiVersion = cfg.apiVersion
                sourceRoots = listOf(ktSrcRoot.toFile())
                javaSourceRoots = listOf(javaSrcRoot.toFile())
                libraries = cfg.classpath
                projectBaseDir = workDir.toFile()
                outputBaseDir = outBase.toFile()
                cachesDir = cacheDir.toFile()
                kotlinOutputDir = ktOut.toFile()
                javaOutputDir = javaOut.toFile()
                resourceOutputDir = resOut.toFile()
                classOutputDir = clsOut.toFile()
                jdkHome = File(System.getProperty("java.home"))
                processorOptions = cfg.options
            }.build()

            val urls = cfg.processorClasspath.map { it.toURI().toURL() }.toTypedArray()
            URLClassLoader(urls, Ksp2BridgeMain::class.java.classLoader).use { loader ->
                val providers = ServiceLoader.load(
                    SymbolProcessorProvider::class.java,
                    loader,
                ).toList()
                check(providers.isNotEmpty()) {
                    "No KSP SymbolProcessorProvider found on processor classpath"
                }
                val logger = KspGradleLogger(KspGradleLogger.LOGGING_LEVEL_WARN)
                val exit = KotlinSymbolProcessing(kspConfig, providers, logger).execute()
                check(exit == KotlinSymbolProcessing.ExitCode.OK) {
                    "KSP2 failed for module '${cfg.moduleName}' with exit code: $exit"
                }
            }

            cfg.outKtSrcJar?.let { output ->
                BridgeSupport.zipDeterministic(ktOut, output) { file ->
                    ktSuppressHeader(file, cfg.ktSuppressRules)
                }
            }
            cfg.outJavaSrcJar?.let { BridgeSupport.zipDeterministic(javaOut, it) }
            cfg.outResJar?.let { BridgeSupport.zipDeterministic(resOut, it) }
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private data class SuppressRule(val fileSuffix: String, val diagnostic: String)

    private val DEFAULT_KT_SUPPRESS_RULES = listOf(
        // KotlinPoet emits explicit public visibility modifiers on generated declarations.
        SuppressRule(".kt", "REDUNDANT_VISIBILITY_MODIFIER"),
        // Room emits mutable SQL bind indices for single-parameter statements.
        SuppressRule("_Impl.kt", "CAN_BE_VAL"),
    )

    private data class CliConfig(
        val moduleName: String,
        val jvmTarget: String,
        val languageVersion: String,
        val apiVersion: String,
        val srcFiles: List<File>,
        val srcJars: List<File>,
        val classpath: List<File>,
        val processorClasspath: List<File>,
        val options: Map<String, String>,
        val ktSuppressRules: List<SuppressRule>,
        val outKtSrcJar: Path?,
        val outJavaSrcJar: Path?,
        val outResJar: Path?,
    )

    private fun parseCliArgs(args: List<String>): CliConfig {
        val parser = ArgParser.parse(args)
        val suppressRules = parser.strings("--kt-suppress")
            .map(::parseSuppressRule)
            .ifEmpty { DEFAULT_KT_SUPPRESS_RULES }
        val cfg = CliConfig(
            moduleName = parser.string("--module-name", "module"),
            jvmTarget = parser.string("--jvm-target", "17"),
            languageVersion = parser.string("--language-version", "2.5"),
            apiVersion = parser.string("--api-version", "2.5"),
            srcFiles = parser.files("--src"),
            srcJars = parser.files("--srcjar"),
            classpath = parser.files("--cp"),
            processorClasspath = parser.files("--processor-cp"),
            options = parser.keyValues("--option"),
            ktSuppressRules = suppressRules,
            outKtSrcJar = parser.path("--out-kt-srcjar"),
            outJavaSrcJar = parser.path("--out-java-srcjar"),
            outResJar = parser.path("--out-res-jar"),
        )
        parser.requireAllConsumed()
        return cfg
    }

    private fun ktSuppressHeader(file: String, rules: List<SuppressRule>): String {
        if (!file.endsWith(".kt")) return ""
        val diagnostics = rules
            .asSequence()
            .filter { file.endsWith(it.fileSuffix) }
            .map { it.diagnostic }
            .distinct()
            .toList()
        if (diagnostics.isEmpty()) return ""
        return diagnostics.joinToString(
            prefix = "@file:Suppress(",
            postfix = ")\n",
            separator = ", ",
        ) { "\"$it\"" }
    }

    private fun parseSuppressRule(raw: String): SuppressRule {
        val eq = raw.indexOf('=')
        val suffix = if (eq >= 0) raw.substring(0, eq) else ".kt"
        val diagnostic = if (eq >= 0) raw.substring(eq + 1) else raw
        require(suffix.isNotEmpty() && diagnostic.isNotEmpty()) {
            "Invalid --kt-suppress rule: $raw"
        }
        return SuppressRule(suffix, diagnostic)
    }

    internal fun resolveZipEntryTarget(root: Path, entryName: String): Path {
        val normalizedRoot = root.toAbsolutePath().normalize()
        val candidate = normalizedRoot.resolve(entryName).normalize()
        require(candidate.startsWith(normalizedRoot) && candidate != normalizedRoot) {
            "Refusing to extract zip entry outside target root: $entryName"
        }
        return candidate
    }

    private fun stageSources(
        srcFiles: List<File>,
        srcJars: List<File>,
        ktSrcRoot: Path,
        javaSrcRoot: Path,
    ) {
        srcFiles.forEachIndexed { idx, f ->
            val root = if (f.name.endsWith(".java")) javaSrcRoot else ktSrcRoot
            val dest = root.resolve("s$idx/${f.name}")
            Files.createDirectories(dest.parent)
            Files.copy(f.toPath(), dest)
        }
        srcJars.forEachIndexed { idx, jar ->
            ZipInputStream(Files.newInputStream(jar.toPath())).use { zis ->
                while (true) {
                    val e = zis.nextEntry ?: break
                    if (e.isDirectory) continue
                    val target = when {
                        e.name.endsWith(".kt") ->
                            resolveZipEntryTarget(ktSrcRoot.resolve("sj$idx"), e.name)

                        e.name.endsWith(".java") ->
                            resolveZipEntryTarget(javaSrcRoot.resolve("sj$idx"), e.name)

                        else -> null
                    }
                    if (target != null) {
                        Files.createDirectories(target.parent)
                        Files.write(target, zis.readAllBytes())
                    }
                }
            }
        }
    }
}

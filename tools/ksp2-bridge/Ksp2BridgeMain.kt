package buildtools.ksp2

import com.google.devtools.ksp.impl.KotlinSymbolProcessing
import com.google.devtools.ksp.processing.KSPJvmConfig
import com.google.devtools.ksp.processing.KspGradleLogger
import com.google.devtools.ksp.processing.SymbolProcessorProvider
import java.io.BufferedOutputStream
import java.io.BufferedReader
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.InputStreamReader
import java.io.PrintStream
import java.net.URLClassLoader
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.time.LocalDateTime
import java.util.ServiceLoader
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream
import kotlin.system.exitProcess

/**
 * Hermetic KSP2 runner supporting multi-round processing, declared extra outputs (e.g. manifest.out),
 * single-shot execution, and Bazel JSON Persistent Worker mode (--persistent_worker).
 */
object Ksp2BridgeMain {
    private val FIXED_ZIP_TIME: LocalDateTime = LocalDateTime.of(1980, 1, 1, 0, 0, 0)

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        if (rawArgs.size == 1 && rawArgs[0] == "--persistent_worker") {
            runPersistentWorker()
            exitProcess(0)
        }
        runOnce(expandArgs(rawArgs.toList()))
        // KSP2 Analysis API spawns a non-daemon IntelliJ pooled thread with a 60s idle timeout.
        exitProcess(0)
    }

    private fun runPersistentWorker() {
        val realOut = System.out
        val reader = BufferedReader(InputStreamReader(System.`in`, StandardCharsets.UTF_8))
        while (true) {
            val line = reader.readLine()?.trim() ?: break
            if (line.isEmpty()) continue
            val requestId = parseJsonInt(line, "requestId")
            val reqArgs = parseJsonStringArray(line, "arguments")
            val captured = ByteArrayOutputStream()
            val captureStream = PrintStream(captured, true, StandardCharsets.UTF_8)
            var exitCode = 0
            val prevErr = System.err
            System.setOut(captureStream)
            System.setErr(captureStream)
            try {
                runOnce(expandArgs(reqArgs))
            } catch (t: Throwable) {
                t.printStackTrace(captureStream)
                exitCode = 1
            } finally {
                captureStream.flush()
                System.setOut(realOut)
                System.setErr(prevErr)
            }
            val output = captured.toString(StandardCharsets.UTF_8)
            val idField = if (requestId != 0) ",\"requestId\":$requestId" else ""
            realOut.println("{\"exitCode\":$exitCode,\"output\":\"${jsonEscape(output)}\"$idField}")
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

            cfg.outKtSrcJar?.let { zipDeterministic(ktOut, it) }
            cfg.outJavaSrcJar?.let { zipDeterministic(javaOut, it) }
            cfg.outResJar?.let { zipDeterministic(resOut, it) }
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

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
        val outKtSrcJar: Path?,
        val outJavaSrcJar: Path?,
        val outResJar: Path?,
    )

    private fun parseCliArgs(args: List<String>): CliConfig {
        var moduleName = "module"
        var jvmTarget = "17"
        var languageVersion = "2.5"
        var apiVersion = "2.5"
        val srcFiles = mutableListOf<File>()
        val srcJars = mutableListOf<File>()
        val classpath = mutableListOf<File>()
        val processorClasspath = mutableListOf<File>()
        val options = linkedMapOf<String, String>()
        var outKtSrcJar: Path? = null
        var outJavaSrcJar: Path? = null
        var outResJar: Path? = null

        var i = 0
        while (i < args.size) {
            when (val flag = args[i]) {
                "--module-name" -> moduleName = args[++i]

                "--jvm-target" -> jvmTarget = args[++i]

                "--language-version" -> languageVersion = args[++i]

                "--api-version" -> apiVersion = args[++i]

                "--src" -> srcFiles += File(args[++i])

                "--srcjar" -> srcJars += File(args[++i])

                "--cp" -> classpath += File(args[++i])

                "--processor-cp" -> processorClasspath += File(args[++i])

                "--option" -> {
                    val kv = args[++i]
                    val eq = kv.indexOf('=')
                    require(eq >= 0) { "Invalid --option: $kv" }
                    options[kv.substring(0, eq)] = kv.substring(eq + 1)
                }

                "--out-kt-srcjar" -> outKtSrcJar = Path.of(args[++i])

                "--out-java-srcjar" -> outJavaSrcJar = Path.of(args[++i])

                "--out-res-jar" -> outResJar = Path.of(args[++i])

                else -> error("Unknown flag: $flag")
            }
            i++
        }
        return CliConfig(
            moduleName = moduleName,
            jvmTarget = jvmTarget,
            languageVersion = languageVersion,
            apiVersion = apiVersion,
            srcFiles = srcFiles,
            srcJars = srcJars,
            classpath = classpath,
            processorClasspath = processorClasspath,
            options = options,
            outKtSrcJar = outKtSrcJar,
            outJavaSrcJar = outJavaSrcJar,
            outResJar = outResJar,
        )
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
                        e.name.endsWith(".kt") -> ktSrcRoot.resolve("sj$idx/${e.name}")
                        e.name.endsWith(".java") -> javaSrcRoot.resolve("sj$idx/${e.name}")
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

    private fun expandArgs(rawArgs: List<String>): List<String> = buildList {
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

    private fun zipDeterministic(dir: Path, outZip: Path) {
        Files.createDirectories(outZip.toAbsolutePath().parent)
        val files = Files.walk(dir).use { stream ->
            stream.filter(Files::isRegularFile)
                .sorted(compareBy { dir.relativize(it).toString().replace('\\', '/') })
                .toList()
        }
        ZipOutputStream(BufferedOutputStream(FileOutputStream(outZip.toFile()))).use { zos ->
            for (f in files) {
                val rel = dir.relativize(f).toString().replace('\\', '/')
                zos.putNextEntry(ZipEntry(rel).apply { timeLocal = FIXED_ZIP_TIME })
                zos.write(Files.readAllBytes(f))
                zos.closeEntry()
            }
        }
    }

    private fun parseJsonInt(json: String, key: String): Int {
        val needle = "\"$key\""
        val k = json.indexOf(needle)
        if (k < 0) return 0
        val c = json.indexOf(':', k + needle.length)
        if (c < 0) return 0
        var i = c + 1
        while (i < json.length && json[i].isWhitespace()) i++
        val start = i
        while (i < json.length && (json[i].isDigit() || json[i] == '-')) i++
        return if (i > start) json.substring(start, i).toInt() else 0
    }

    private fun parseJsonStringArray(json: String, key: String): List<String> {
        val out = mutableListOf<String>()
        val needle = "\"$key\""
        val k = json.indexOf(needle)
        if (k < 0) return out
        val arrStart = json.indexOf('[', k + needle.length)
        if (arrStart < 0) return out
        var i = arrStart + 1
        while (i < json.length) {
            while (i < json.length && (json[i].isWhitespace() || json[i] == ',')) i++
            if (i >= json.length || json[i] == ']' || json[i] != '"') break
            i++
            val sb = StringBuilder()
            while (i < json.length && json[i] != '"') {
                val ch = json[i++]
                if (ch == '\\' && i < json.length) {
                    when (val esc = json[i++]) {
                        'n' -> sb.append('\n')

                        'r' -> sb.append('\r')

                        't' -> sb.append('\t')

                        '"', '\\', '/' -> sb.append(esc)

                        'u' -> {
                            sb.append(json.substring(i, i + 4).toInt(16).toChar())
                            i += 4
                        }

                        else -> sb.append(esc)
                    }
                } else {
                    sb.append(ch)
                }
            }
            if (i < json.length && json[i] == '"') i++
            out += sb.toString()
        }
        return out
    }

    private fun jsonEscape(s: String): String = buildString(s.length + 16) {
        for (c in s) {
            when (c) {
                '"' -> append("\\\"")
                '\\' -> append("\\\\")
                '\n' -> append("\\n")
                '\r' -> append("\\r")
                '\t' -> append("\\t")
                else -> if (c.code < 0x20) append("\\u%04x".format(c.code)) else append(c)
            }
        }
    }
}

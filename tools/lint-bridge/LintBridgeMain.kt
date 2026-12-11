package buildtools.lint

import com.android.tools.lint.Main as LintMain
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import kotlin.system.exitProcess

/**
 * Generates an Android Lint project.xml descriptor from Bazel module inputs
 * and invokes com.android.tools.lint.Main with --exitcode and -Werror.
 */
object LintBridgeMain {
    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(expandArgs(rawArgs))
        val workDir = Files.createTempDirectory("android-lint-bridge-")
        val exitCode = try {
            val projectXml = workDir.resolve("project.xml")
            val cacheDir = Files.createDirectories(workDir.resolve("cache"))
            val effectiveManifest = prepareManifest(cfg, workDir)
            Files.writeString(
                projectXml,
                renderProjectXml(cfg, cacheDir, effectiveManifest),
                StandardCharsets.UTF_8,
            )

            val lintArgs = buildList {
                add("--project")
                add(projectXml.toString())
                add("--offline")
                add("--exitcode")
                if (cfg.disabledIssues.isNotEmpty()) {
                    add("--disable")
                    add(cfg.disabledIssues.joinToString(","))
                }
                if (cfg.enabledIssues.isNotEmpty()) {
                    add("--enable")
                    add(cfg.enabledIssues.joinToString(","))
                }
                if (cfg.werror) add("-Werror")
                cfg.lintConfig?.let {
                    add("--config")
                    add(it.toString())
                }
                add("--text")
                val report = cfg.outReport
                if (report != null) {
                    Files.createDirectories(report.parent)
                    add(report.toString())
                } else {
                    add("stdout")
                }
            }

            val code = LintMain().run(lintArgs.toTypedArray())
            cfg.outReport?.takeIf(Files::exists)?.let { report ->
                val content = Files.readString(report, StandardCharsets.UTF_8)
                if (content.isNotBlank()) System.err.println(content)
            }
            code
        } finally {
            workDir.toFile().deleteRecursively()
        }
        // Explicit exit avoids non-daemon Analysis API thread idle timeout.
        exitProcess(exitCode)
    }

    private data class Config(
        val projectName: String,
        val moduleDir: Path?,
        val compileSdk: String,
        val minSdk: String,
        val targetSdk: String,
        val library: Boolean,
        val werror: Boolean,
        val manifest: Path?,
        val androidJar: Path?,
        val lintConfig: Path?,
        val outReport: Path?,
        val disabledIssues: List<String>,
        val enabledIssues: List<String>,
        val srcs: List<Path>,
        val testSrcs: List<Path>,
        val resDirs: List<Path>,
        val classpath: List<Path>,
        val lintChecks: List<Path>,
    )

    private fun parseArgs(args: List<String>): Config {
        var projectName = "module"
        var moduleDir: Path? = null
        var compileSdk = "37"
        var minSdk = "29"
        var targetSdk = "37"
        var library = true
        var werror = true
        var manifest: Path? = null
        var androidJar: Path? = null
        var lintConfig: Path? = null
        var outReport: Path? = null
        val disabledIssues = mutableListOf<String>()
        val enabledIssues = mutableListOf<String>()
        val srcs = mutableListOf<Path>()
        val testSrcs = mutableListOf<Path>()
        val resDirs = mutableListOf<Path>()
        val classpath = mutableListOf<Path>()
        val lintChecks = mutableListOf<Path>()

        var i = 0
        while (i < args.size) {
            when (val flag = args[i]) {
                "--name" -> projectName = args[++i]
                "--module-dir" -> moduleDir = Path.of(args[++i]).toAbsolutePath()
                "--compile-sdk" -> compileSdk = args[++i]
                "--min-sdk" -> minSdk = args[++i]
                "--target-sdk" -> targetSdk = args[++i]
                "--library" -> library = args[++i].toBooleanStrict()
                "--werror" -> werror = args[++i].toBooleanStrict()
                "--manifest" -> manifest = Path.of(args[++i]).toAbsolutePath()
                "--android-jar" -> androidJar = Path.of(args[++i]).toAbsolutePath()
                "--lint-config" -> lintConfig = Path.of(args[++i]).toAbsolutePath()
                "--disable" -> disabledIssues += args[++i]
                "--enable" -> enabledIssues += args[++i]
                "--src" -> srcs.add(Path.of(args[++i]).toAbsolutePath())
                "--test-src" -> testSrcs.add(Path.of(args[++i]).toAbsolutePath())
                "--res-dir" -> resDirs.add(Path.of(args[++i]).toAbsolutePath())
                "--cp" -> classpath.add(Path.of(args[++i]).toAbsolutePath())
                "--lint-check" -> lintChecks.add(Path.of(args[++i]).toAbsolutePath())
                "--out-report" -> outReport = Path.of(args[++i]).toAbsolutePath()
                else -> error("Unknown flag: $flag")
            }
            i++
        }
        return Config(
            projectName = projectName,
            moduleDir = moduleDir,
            compileSdk = compileSdk,
            minSdk = minSdk,
            targetSdk = targetSdk,
            library = library,
            werror = werror,
            manifest = manifest,
            androidJar = androidJar,
            lintConfig = lintConfig,
            outReport = outReport,
            disabledIssues = disabledIssues,
            enabledIssues = enabledIssues,
            srcs = srcs,
            testSrcs = testSrcs,
            resDirs = resDirs,
            classpath = classpath,
            lintChecks = lintChecks,
        )
    }

    private fun prepareManifest(cfg: Config, workDir: Path): Path {
        val usesSdk =
            "<uses-sdk android:minSdkVersion=\"${cfg.minSdk}\" " +
                "android:targetSdkVersion=\"${cfg.targetSdk}\" />"
        val out = workDir.resolve("AndroidManifest.xml")
        val src = cfg.manifest
        if (src == null) {
            Files.writeString(
                out,
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n" +
                    "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n" +
                    "    $usesSdk\n" +
                    "</manifest>\n",
                StandardCharsets.UTF_8,
            )
            return out
        }
        val text = Files.readString(src, StandardCharsets.UTF_8)
        if ("<uses-sdk" in text) {
            return src
        }
        val patched = if (Regex("<manifest\\s*/>").containsMatchIn(text)) {
            Regex("<manifest\\s*/>").replaceFirst(
                text,
                "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n" +
                    "    $usesSdk\n</manifest>",
            )
        } else {
            val tagEnd = Regex("<manifest\\b[^>]*>").find(text)
            if (tagEnd != null) {
                text.substring(0, tagEnd.range.last + 1) +
                    "\n    $usesSdk" +
                    text.substring(tagEnd.range.last + 1)
            } else {
                text
            }
        }
        Files.writeString(out, patched, StandardCharsets.UTF_8)
        return out
    }

    private fun renderProjectXml(cfg: Config, cacheDir: Path, manifest: Path): String =
        buildString {
            appendLine("<?xml version=\"1.0\" encoding=\"utf-8\"?>")
            appendLine("<project>")
            cfg.moduleDir?.let { appendLine("  <root dir=\"${escape(it.toString())}\"/>") }
            cfg.androidJar?.let { jar ->
                val sdkDir = jar.parent.parent.parent
                appendLine("  <sdk dir=\"${escape(sdkDir.toString())}\"/>")
            }
            appendLine("  <cache dir=\"${escape(cacheDir.toString())}\"/>")
            appendLine(
                "  <module name=\"${escape(cfg.projectName)}\" android=\"true\" " +
                    "library=\"${cfg.library}\" " +
                    "compile-sdk-version=\"${escape(cfg.compileSdk)}\" desugar=\"full\">",
            )
            appendLine("    <manifest file=\"${escape(manifest.toString())}\"/>")
            appendLine("    <merged-manifest file=\"${escape(manifest.toString())}\"/>")
            cfg.srcs.forEach { appendLine("    <src file=\"${escape(it.toString())}\"/>") }
            cfg.testSrcs.forEach {
                appendLine("    <src file=\"${escape(it.toString())}\" test=\"true\"/>")
            }
            cfg.resDirs.forEach { appendLine("    <resource dir=\"${escape(it.toString())}\"/>") }
            cfg.classpath.forEach {
                appendLine("    <classpath jar=\"${escape(it.toString())}\"/>")
            }
            cfg.lintChecks.forEach {
                appendLine("    <lint-checks jar=\"${escape(it.toString())}\"/>")
            }
            appendLine("  </module>")
            appendLine("</project>")
        }

    private fun escape(s: String): String =
        s.replace("&", "&amp;").replace("\"", "&quot;").replace("<", "&lt;").replace(">", "&gt;")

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

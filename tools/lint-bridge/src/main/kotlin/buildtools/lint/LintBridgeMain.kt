package buildtools.lint

import buildtools.common.ArgParser
import com.android.tools.lint.Main as LintMain
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import javax.xml.XMLConstants
import javax.xml.parsers.DocumentBuilderFactory
import javax.xml.transform.OutputKeys
import javax.xml.transform.TransformerFactory
import javax.xml.transform.dom.DOMSource
import javax.xml.transform.stream.StreamResult
import kotlin.system.exitProcess
import org.w3c.dom.Element
import org.w3c.dom.Node

/**
 * Generates an Android Lint project.xml descriptor from Bazel module inputs
 * and invokes com.android.tools.lint.Main with --exitcode and -Werror.
 */
object LintBridgeMain {
    private const val ANDROID_NS = "http://schemas.android.com/apk/res/android"
    private const val XMLNS_NS = "http://www.w3.org/2000/xmlns/"

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(rawArgs)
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
                add("-Wall")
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

    private fun parseArgs(rawArgs: Array<String>): Config {
        val parser = ArgParser.parse(rawArgs)
        val cfg = Config(
            projectName = parser.string("--name", "module"),
            moduleDir = parser.path("--module-dir", absolute = true),
            compileSdk = parser.string("--compile-sdk", "37"),
            minSdk = parser.string("--min-sdk", "29"),
            targetSdk = parser.string("--target-sdk", "37"),
            library = parser.boolean("--library", true),
            werror = parser.boolean("--werror", true),
            manifest = parser.path("--manifest", absolute = true),
            androidJar = parser.path("--android-jar", absolute = true),
            lintConfig = parser.path("--lint-config", absolute = true),
            outReport = parser.path("--out-report", absolute = true),
            disabledIssues = parser.strings("--disable"),
            enabledIssues = parser.strings("--enable"),
            srcs = parser.paths("--src", absolute = true),
            testSrcs = parser.paths("--test-src", absolute = true),
            resDirs = parser.paths("--res-dir", absolute = true),
            classpath = parser.paths("--cp", absolute = true),
            lintChecks = parser.paths("--lint-check", absolute = true),
        )
        parser.requireAllConsumed()
        return cfg
    }

    private fun prepareManifest(cfg: Config, workDir: Path): Path {
        val builder = DocumentBuilderFactory.newDefaultInstance().apply {
            isNamespaceAware = true
            setFeature(XMLConstants.FEATURE_SECURE_PROCESSING, true)
            setFeature("http://apache.org/xml/features/disallow-doctype-decl", true)
            setFeature("http://xml.org/sax/features/external-general-entities", false)
            setFeature("http://xml.org/sax/features/external-parameter-entities", false)
            setFeature(
                "http://apache.org/xml/features/nonvalidating/load-external-dtd",
                false,
            )
            isXIncludeAware = false
            isExpandEntityReferences = false
        }.newDocumentBuilder()

        val src = cfg.manifest
        val doc = if (src == null) {
            builder.newDocument().apply {
                appendChild(createElement("manifest"))
            }
        } else {
            Files.newInputStream(src).use { builder.parse(it) }
        }
        val root: Element? = doc.documentElement
        val manifest = requireNotNull(root) { "Empty XML manifest: $src" }
        require(manifest.localName == "manifest" || manifest.nodeName == "manifest") {
            "Expected <manifest> root element in $src, got <${manifest.nodeName}>"
        }
        if (src != null && hasChildElement(manifest, "uses-sdk")) {
            return src
        }

        val existingPrefix: String? = manifest.lookupPrefix(ANDROID_NS)
        val prefix = if (existingPrefix != null) {
            existingPrefix
        } else {
            manifest.setAttributeNS(XMLNS_NS, "xmlns:android", ANDROID_NS)
            "android"
        }
        val usesSdk = doc.createElement("uses-sdk").apply {
            setAttributeNS(ANDROID_NS, "$prefix:minSdkVersion", cfg.minSdk)
            setAttributeNS(ANDROID_NS, "$prefix:targetSdkVersion", cfg.targetSdk)
        }
        manifest.insertBefore(usesSdk, manifest.firstChild)

        val out = workDir.resolve("AndroidManifest.xml")
        val transformer = TransformerFactory.newDefaultInstance().apply {
            setFeature(XMLConstants.FEATURE_SECURE_PROCESSING, true)
            setAttribute(XMLConstants.ACCESS_EXTERNAL_DTD, "")
            setAttribute(XMLConstants.ACCESS_EXTERNAL_STYLESHEET, "")
        }.newTransformer().apply {
            setOutputProperty(OutputKeys.ENCODING, "UTF-8")
        }
        Files.newOutputStream(out).use { os ->
            transformer.transform(DOMSource(doc), StreamResult(os))
        }
        return out
    }

    private fun hasChildElement(parent: Element, localName: String): Boolean {
        var node: Node? = parent.firstChild
        while (node != null) {
            if (node.nodeType == Node.ELEMENT_NODE &&
                (node.localName == localName || node.nodeName == localName)
            ) {
                return true
            }
            node = node.nextSibling
        }
        return false
    }

    private fun renderProjectXml(cfg: Config, cacheDir: Path, manifest: Path): String =
        buildString {
            appendLine("<?xml version=\"1.0\" encoding=\"utf-8\"?>")
            appendLine("<project>")
            cfg.moduleDir?.let { appendLine("  <root dir=\"${escape(it.toString())}\"/>") }
            cfg.androidJar?.let { jar ->
                val apiVersions = jar.parent.resolve("data/api-versions.xml")
                require(Files.isRegularFile(apiVersions)) {
                    "Missing Android SDK api-versions.xml at $apiVersions " +
                        "(NewApi check would be silently skipped)"
                }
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
}

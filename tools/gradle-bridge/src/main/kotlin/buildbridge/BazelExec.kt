package buildbridge

import com.google.gson.JsonObject
import com.google.gson.JsonParser
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.URI
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.TreeSet
import org.gradle.api.GradleException
import org.gradle.api.logging.Logger
import org.gradle.api.logging.Logging

/** Executes Bazel commands and parses Build Event Protocol (BEP) output file paths. */
internal object BazelExec {
    private const val FAILURE_TAIL_LINES = 40
    private val logger = Logging.getLogger(BazelExec::class.java)

    fun runBazelBuildWithBep(
        workspaceDir: File,
        env: Map<String, String>,
        bazelExe: String,
        bepPrefix: String,
        buildArgs: List<String>,
        execRoot: Path,
        suffix: String,
        failureLabel: String,
        targetLabel: String? = null,
        outputLogger: Logger = logger,
    ): List<Path> {
        val bepFile = Files.createTempFile(bepPrefix, ".json")
        try {
            val cmd = buildList {
                add(bazelExe)
                add("build")
                add("--remote_download_outputs=toplevel")
                add("--build_event_json_file=$bepFile")
                addAll(buildArgs)
            }
            val proc = ProcessBuilder(cmd)
                .directory(workspaceDir)
                .apply { environment().putAll(env) }
                .redirectErrorStream(true)
                .start()
            proc.outputStream.close()
            val tail = ArrayDeque<String>(FAILURE_TAIL_LINES)
            proc.inputStream.bufferedReader(StandardCharsets.UTF_8).use { reader ->
                while (true) {
                    val line = reader.readLine() ?: break
                    outputLogger.lifecycle(line)
                    if (line.isNotBlank()) {
                        if (tail.size == FAILURE_TAIL_LINES) tail.removeFirst()
                        tail.addLast(line)
                    }
                }
            }
            val rc = proc.waitFor()
            if (rc != 0) {
                val detail = tail.joinToString("\n")
                val suffixMsg = if (detail.isEmpty()) "" else ":\n$detail"
                throw GradleException("$failureLabel failed with exit code $rc$suffixMsg")
            }
            return if (targetLabel != null) {
                parseBepTargetFiles(bepFile, execRoot, targetLabel, suffix)
            } else {
                parseBepFiles(bepFile, execRoot, suffix)
            }
        } finally {
            Files.deleteIfExists(bepFile)
        }
    }

    fun parseBepFiles(bepFile: Path, execRoot: Path, suffix: String): List<Path> {
        val found = TreeSet<String>()
        Files.readAllLines(bepFile, StandardCharsets.UTF_8).forEach { line ->
            if (!line.contains(suffix)) return@forEach
            val root = JsonParser.parseString(line).asJsonObject
            val namedSet = root.getAsJsonObject("namedSetOfFiles") ?: return@forEach
            val files = namedSet.getAsJsonArray("files") ?: return@forEach
            for (elem in files) {
                val path = resolveBepFile(elem.asJsonObject, execRoot, suffix) ?: continue
                found.add(path.toAbsolutePath().normalize().toString())
            }
        }
        return found.map(Path::of)
    }

    fun parseBepTargetFiles(
        bepFile: Path,
        execRoot: Path,
        targetLabel: String,
        suffix: String,
    ): List<Path> {
        data class NamedSetEntry(val files: List<Path>, val childIds: List<String>)

        data class CompletedTarget(
            val label: String,
            val defaultSetIds: List<String>,
            val importantFiles: List<Path>,
        )

        val namedSets = HashMap<String, NamedSetEntry>()
        val completedTargets = ArrayList<CompletedTarget>()
        for (line in Files.readAllLines(bepFile, StandardCharsets.UTF_8)) {
            if (line.isBlank()) continue
            val root = JsonParser.parseString(line).asJsonObject
            val idObj = root.getAsJsonObject("id") ?: continue
            val namedSet = root.getAsJsonObject("namedSetOfFiles")
            if (namedSet != null) {
                val setId = idObj.getAsJsonObject("namedSet")?.get("id")?.asString ?: continue
                val setFiles = namedSet.getAsJsonArray("files")
                    ?.mapNotNull { resolveBepFile(it.asJsonObject, execRoot, suffix) }
                    .orEmpty()
                val childIds = namedSet.getAsJsonArray("fileSets")
                    ?.mapNotNull { it.asJsonObject.get("id")?.asString }
                    .orEmpty()
                namedSets[setId] = NamedSetEntry(setFiles, childIds)
                continue
            }
            val completed = root.getAsJsonObject("completed") ?: continue
            val label = idObj.getAsJsonObject("targetCompleted")?.get("label")?.asString
                ?: continue
            val defaultSetIds = completed.getAsJsonArray("outputGroup")
                ?.map { it.asJsonObject }
                ?.filter { it.get("name")?.asString == "default" }
                ?.flatMap { group ->
                    group.getAsJsonArray("fileSets")
                        ?.mapNotNull { it.asJsonObject.get("id")?.asString }
                        .orEmpty()
                }
                .orEmpty()
            val important = completed.getAsJsonArray("importantOutput")
                ?.mapNotNull { resolveBepFile(it.asJsonObject, execRoot, suffix) }
                .orEmpty()
            completedTargets.add(CompletedTarget(label, defaultSetIds, important))
        }

        val normalizedWanted = normalizeTargetLabel(targetLabel)
        val matched = completedTargets.firstOrNull {
            normalizeTargetLabel(it.label) == normalizedWanted
        } ?: completedTargets.singleOrNull()
        if (matched != null) {
            val found = TreeSet<String>()
            val visited = HashSet<String>()
            val queue = ArrayDeque(matched.defaultSetIds)
            while (queue.isNotEmpty()) {
                val setId = queue.removeFirst()
                if (!visited.add(setId)) continue
                val entry = namedSets[setId] ?: continue
                for (path in entry.files) {
                    found.add(path.toAbsolutePath().normalize().toString())
                }
                for (childId in entry.childIds) {
                    if (childId !in visited) queue.addLast(childId)
                }
            }
            if (found.isEmpty()) {
                for (path in matched.importantFiles) {
                    found.add(path.toAbsolutePath().normalize().toString())
                }
            }
            if (found.isNotEmpty()) {
                return found.map(Path::of)
            }
        }
        return parseBepFiles(bepFile, execRoot, suffix)
    }

    fun runCapture(dir: File, env: Map<String, String>, cmd: List<String>): String {
        val proc = ProcessBuilder(cmd)
            .directory(dir)
            .apply { environment().putAll(env) }
            .redirectErrorStream(false)
            .start()
        proc.outputStream.close()
        val out = ByteArrayOutputStream()
        val err = ByteArrayOutputStream()
        val tOut = Thread { proc.inputStream.copyTo(out) }.apply { start() }
        val tErr = Thread { proc.errorStream.copyTo(err) }.apply { start() }
        val rc = proc.waitFor()
        tOut.join()
        tErr.join()
        if (rc != 0) {
            throw GradleException(
                "Command ${cmd.joinToString(" ")} failed ($rc):\n${err.toString(Charsets.UTF_8)}",
            )
        }
        return out.toString(Charsets.UTF_8)
    }

    private fun resolveBepFile(obj: JsonObject, execRoot: Path, suffix: String): Path? {
        val name = obj.get("name")?.asString ?: return null
        if (!name.endsWith(suffix)) return null
        val uri = obj.get("uri")?.asString
        val path = if (uri != null && uri.startsWith("file://")) {
            Path.of(URI.create(uri))
        } else {
            val prefixes = obj.getAsJsonArray("pathPrefix")
                ?.map { it.asString }
                .orEmpty()
            execRoot.resolve((prefixes + name).joinToString("/"))
        }
        return path.takeIf { Files.isRegularFile(it) }
    }

    private fun normalizeTargetLabel(label: String): String =
        label.removePrefix("@@").removePrefix("@")
}

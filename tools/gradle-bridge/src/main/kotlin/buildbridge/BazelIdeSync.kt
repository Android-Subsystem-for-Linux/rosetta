package buildbridge

import com.google.gson.Gson
import com.google.gson.GsonBuilder
import com.google.gson.JsonObject
import com.google.gson.JsonParser
import com.google.gson.annotations.SerializedName
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.URI
import java.nio.charset.StandardCharsets
import java.nio.file.AtomicMoveNotSupportedException
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import java.util.TreeMap
import java.util.TreeSet
import java.util.UUID
import java.util.zip.ZipFile
import org.gradle.api.GradleException
import org.gradle.api.initialization.Settings
import org.gradle.api.logging.Logger
import org.gradle.api.logging.Logging

/**
 * Runs the Bazel IDE Aspect to discover all Kotlin/Android modules, unpacks generated `.srcjar`s
 * and generated resources under `.ide/generated/`, and caches the resolved model in
 * `.ide/sync-model.json` so non-sync build invocations skip aspect re-evaluation.
 */
internal object BazelIdeSync {
    private const val FAILURE_TAIL_LINES = 40
    private val logger = Logging.getLogger(BazelIdeSync::class.java)
    private val gson: Gson = GsonBuilder().setPrettyPrinting().create()

    internal data class TargetInfo(
        val label: String = "",
        @SerializedName("package") val pkg: String = "",
        val name: String = "",
        val kind: String = "",
        @SerializedName("custom_package") val customPackage: String = "",
        @SerializedName("is_android") val isAndroid: Boolean = false,
        @SerializedName("is_testonly") val isTestOnly: Boolean = false,
        @SerializedName("enable_compose") val enableCompose: Boolean = false,
        @SerializedName("enable_parcelize") val enableParcelize: Boolean = false,
        @SerializedName("enable_serialization") val enableSerialization: Boolean = false,
        val srcs: List<String> = emptyList(),
        val srcjars: List<String> = emptyList(),
        val manifest: String = "",
        @SerializedName("res_dirs") val resDirs: List<String> = emptyList(),
        @SerializedName("gen_res_dirs") val genResDirs: List<String> = emptyList(),
        @SerializedName("compile_jars") val compileJars: List<String> = emptyList(),
        @SerializedName("maven_coords") val mavenCoords: List<String> = emptyList(),
        @SerializedName("maven_repos") val mavenRepos: List<String> = emptyList(),
        @SerializedName("maven_jar_coords") val mavenJarCoords: Map<String, String> = emptyMap(),
        @SerializedName("direct_deps") val directDeps: List<String> = emptyList(),
    )

    internal data class ModuleModel(
        val pkg: String,
        val gradlePath: String,
        val isApp: Boolean,
        val isAndroid: Boolean,
        val namespace: String,
        val enableCompose: Boolean,
        val enableParcelize: Boolean,
        val enableSerialization: Boolean,
        val mainSrcDirs: List<String>,
        val unitTestSrcDirs: List<String>,
        val androidTestSrcDirs: List<String>,
        val resDirs: List<String>,
        val genResDirs: List<String>,
        val manifest: String,
        val srcjars: List<String>,
        val unitTestSrcjars: List<String> = emptyList(),
        val androidTestSrcjars: List<String> = emptyList(),
        val projectDeps: List<String>,
        val testProjectDeps: List<String>,
        val androidTestProjectDeps: List<String> = emptyList(),
        val compileJars: List<String>,
        val unitTestCompileJars: List<String>,
        val androidTestCompileJars: List<String>,
        val mavenCoords: List<String> = emptyList(),
        val unitTestMavenCoords: List<String> = emptyList(),
        val androidTestMavenCoords: List<String> = emptyList(),
    )

    internal data class SyncModel(
        val execRoot: String,
        val mavenRepos: List<String> = emptyList(),
        val modules: List<ModuleModel>,
    )

    fun syncOrLoad(
        settings: Settings,
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        ext: BazelIdeExtension,
    ): SyncModel {
        val ideDir = File(workspaceDir, ".ide")
        val modelFile = File(ideDir, "sync-model.json")
        if (!shouldRunAspect(settings, modelFile)) {
            return gson.fromJson(modelFile.readText(Charsets.UTF_8), SyncModel::class.java)
        }
        return runAspectSync(workspaceDir, bazelExe, versions, ext, ideDir, modelFile)
    }

    fun runAspectSync(
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        ext: BazelIdeExtension,
        ideDir: File = File(workspaceDir, ".ide"),
        modelFile: File = File(ideDir, "sync-model.json"),
    ): SyncModel {
        val env = BazelBootstrap.buildEnv(workspaceDir, versions.ndkVersion)
        val execRoot = Path.of(
            runCapture(workspaceDir, env, listOf(bazelExe.absolutePath, "info", "execution_root"))
                .trim(),
        )
        val infoFiles = queryAspectInfoFiles(workspaceDir, env, bazelExe, execRoot, ext)
        val targets = infoFiles.map { path ->
            gson.fromJson(Files.readString(path, StandardCharsets.UTF_8), TargetInfo::class.java)
        }
        val modules = aggregateModules(targets, ext.appPackage)
        val mavenRepos = targets.flatMap { it.mavenRepos }.toSortedSet().toList()
        materializeGenerated(execRoot, ideDir.toPath().resolve("generated"), modules)

        val model = SyncModel(
            execRoot = execRoot.toAbsolutePath().toString(),
            mavenRepos = mavenRepos,
            modules = modules,
        )
        ideDir.mkdirs()
        modelFile.writeText(gson.toJson(model) + "\n", Charsets.UTF_8)
        logger.lifecycle("Synced ${modules.size} Bazel modules for IDE indexing.")
        return model
    }

    private fun shouldRunAspect(settings: Settings, modelFile: File): Boolean {
        if (!modelFile.isFile) return true
        val forceProp = settings.gradle.startParameter.projectProperties["bazel.ide.sync"]
        if (forceProp.equals("true", ignoreCase = true)) return true
        if (forceProp.equals("false", ignoreCase = true)) return false
        return System.getProperty("idea.sync.active").equals("true", ignoreCase = true)
    }

    private fun queryAspectInfoFiles(
        workspaceDir: File,
        env: Map<String, String>,
        bazelExe: File,
        execRoot: Path,
        ext: BazelIdeExtension,
    ): List<Path> {
        val extraArgs = buildList {
            add("--aspects=${ext.aspect}")
            add("--output_groups=ide_info,ide_artifacts")
            addAll(ext.ideTargets)
        }
        logger.lifecycle(
            "Syncing IDE model via Bazel aspect (${ext.ideTargets.size} targets)...",
        )
        val found = runBazelBuildWithBep(
            workspaceDir = workspaceDir,
            env = env,
            bazelExe = bazelExe.absolutePath,
            bepPrefix = "bazel-ide-sync-bep-",
            buildArgs = extraArgs,
            execRoot = execRoot,
            suffix = ".ide-info.json",
            failureLabel = "Bazel IDE aspect sync",
        )
        if (found.isEmpty()) {
            throw GradleException("Bazel IDE aspect produced zero .ide-info.json descriptors")
        }
        return found
    }

    internal fun runBazelBuildWithBep(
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
                add("--remote_download_toplevel")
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

    internal fun parseBepFiles(bepFile: Path, execRoot: Path, suffix: String): List<Path> {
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

    internal fun parseBepTargetFiles(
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

    private fun aggregateModules(
        targets: List<TargetInfo>,
        appPackage: String,
    ): List<ModuleModel> {
        val globalJarToCoord = HashMap<String, String>()
        for (t in targets) {
            globalJarToCoord.putAll(t.mavenJarCoords)
        }
        val byPkg = TreeMap<String, MutableList<TargetInfo>>()
        for (t in targets) {
            if (t.pkg.isEmpty() || t.pkg.startsWith("bazel/") || t.pkg.startsWith("tools/")) {
                continue
            }
            byPkg.computeIfAbsent(t.pkg) { mutableListOf() }.add(t)
        }
        val includedPkgs = byPkg.keys.toSet()
        val androidPkgs = resolveAndroidPackages(byPkg, globalJarToCoord, appPackage)
        val models = byPkg.map { (pkg, group) ->
            buildModuleModel(
                pkg = pkg,
                group = group,
                includedPkgs = includedPkgs,
                isAndroid = pkg in androidPkgs,
                globalJarToCoord = globalJarToCoord,
                appPackage = appPackage,
            )
        }
        val seenPaths = HashMap<String, String>()
        for (model in models) {
            val prev = seenPaths.put(model.gradlePath, model.pkg)
            require(prev == null) {
                "Duplicate Gradle path ${model.gradlePath} for Bazel packages '$prev' and '${model.pkg}'"
            }
        }
        return models
    }

    private fun resolveAndroidPackages(
        byPkg: Map<String, List<TargetInfo>>,
        globalJarToCoord: Map<String, String>,
        appPackage: String,
    ): Set<String> {
        val includedPkgs = byPkg.keys
        val androidPkgs = HashSet<String>()
        val depPkgsByPkg = HashMap<String, Set<String>>(byPkg.size)
        for ((pkg, group) in byPkg) {
            val isDirectlyAndroid = pkg == appPackage || group.any { t ->
                t.isAndroid ||
                    t.mavenCoords.any { it.endsWith("@aar") } ||
                    t.compileJars.any { globalJarToCoord[it]?.endsWith("@aar") == true }
            }
            if (isDirectlyAndroid) androidPkgs.add(pkg)
            depPkgsByPkg[pkg] = group.flatMap { t ->
                t.directDeps.mapNotNull(::packageOfLabel)
            }.filterTo(HashSet()) { it != pkg && it in includedPkgs }
        }
        var changed = true
        while (changed) {
            changed = false
            for ((pkg, depPkgs) in depPkgsByPkg) {
                if (pkg !in androidPkgs && depPkgs.any { it in androidPkgs }) {
                    androidPkgs.add(pkg)
                    changed = true
                }
            }
        }
        return androidPkgs
    }

    private class SourceBucket {
        val srcDirs = TreeSet<String>()
        val srcjars = TreeSet<String>()
        val projectDeps = TreeSet<String>()
        val jars = TreeSet<String>()
        val mavenCoords = TreeSet<String>()

        fun add(roots: List<String>, depPkgs: List<String>, target: TargetInfo) {
            srcDirs.addAll(roots)
            srcjars.addAll(target.srcjars)
            projectDeps.addAll(depPkgs)
            jars.addAll(target.compileJars)
            mavenCoords.addAll(target.mavenCoords)
        }

        fun promoteMappedJars(globalJarToCoord: Map<String, String>) {
            val iter = jars.iterator()
            while (iter.hasNext()) {
                val coord = globalJarToCoord[iter.next()] ?: continue
                mavenCoords.add(coord)
                iter.remove()
            }
        }
    }

    private fun buildModuleModel(
        pkg: String,
        group: List<TargetInfo>,
        includedPkgs: Set<String>,
        isAndroid: Boolean,
        globalJarToCoord: Map<String, String>,
        appPackage: String,
    ): ModuleModel {
        val isApp = pkg == appPackage
        val main = SourceBucket()
        val unitTest = SourceBucket()
        val androidTest = SourceBucket()
        val resDirs = TreeSet<String>()
        val genResDirs = TreeSet<String>()
        var manifest = ""

        for (t in group) {
            resDirs.addAll(t.resDirs)
            genResDirs.addAll(t.genResDirs)
            if (t.manifest.isNotEmpty() && manifest.isEmpty()) manifest = t.manifest
            val depPkgs = t.directDeps.mapNotNull(::packageOfLabel)
                .filter { it != pkg && it in includedPkgs }
            val roots = t.srcs.mapNotNull(::sourceRootOf)
            when {
                !t.isTestOnly -> main.add(roots, depPkgs, t)
                roots.any { it.contains("/src/androidTest/") } -> androidTest.add(roots, depPkgs, t)
                else -> unitTest.add(roots, depPkgs, t)
            }
        }

        main.promoteMappedJars(globalJarToCoord)
        unitTest.promoteMappedJars(globalJarToCoord)
        androidTest.promoteMappedJars(globalJarToCoord)
        pruneCompileJars(includedPkgs, isAndroid, main.jars, unitTest.jars, androidTest.jars)
        unitTest.srcjars.removeAll(main.srcjars)
        androidTest.srcjars.removeAll(main.srcjars)
        unitTest.mavenCoords.removeAll(main.mavenCoords)
        androidTest.mavenCoords.removeAll(main.mavenCoords)
        unitTest.projectDeps.removeAll(main.projectDeps)
        androidTest.projectDeps.removeAll(main.projectDeps)

        return ModuleModel(
            pkg = pkg,
            gradlePath = toGradlePath(pkg),
            isApp = isApp,
            isAndroid = isAndroid,
            namespace = selectNamespace(pkg, group),
            enableCompose = group.any { it.enableCompose },
            enableParcelize = group.any { it.enableParcelize },
            enableSerialization = group.any { it.enableSerialization },
            mainSrcDirs = main.srcDirs.toList(),
            unitTestSrcDirs = unitTest.srcDirs.toList(),
            androidTestSrcDirs = androidTest.srcDirs.toList(),
            resDirs = resDirs.toList(),
            genResDirs = genResDirs.toList(),
            manifest = manifest,
            srcjars = main.srcjars.toList(),
            unitTestSrcjars = unitTest.srcjars.toList(),
            androidTestSrcjars = androidTest.srcjars.toList(),
            projectDeps = main.projectDeps.map(::toGradlePath),
            testProjectDeps = unitTest.projectDeps.map(::toGradlePath),
            androidTestProjectDeps = androidTest.projectDeps.map(::toGradlePath),
            compileJars = main.jars.toList(),
            unitTestCompileJars = unitTest.jars.toList(),
            androidTestCompileJars = androidTest.jars.toList(),
            mavenCoords = main.mavenCoords.toList(),
            unitTestMavenCoords = unitTest.mavenCoords.toList(),
            androidTestMavenCoords = androidTest.mavenCoords.toList(),
        )
    }

    private fun pruneCompileJars(
        includedPkgs: Set<String>,
        isAndroid: Boolean,
        mainJars: MutableSet<String>,
        unitTestJars: MutableSet<String>,
        androidTestJars: MutableSet<String>,
    ) {
        val stripPrefixes = includedPkgs.map { "/bin/$it/" }
        val shouldStrip: (String) -> Boolean = { jar ->
            stripPrefixes.any { jar.contains(it) } ||
                (isAndroid && jar.endsWith("/android.jar") && jar.contains("/platforms/android-"))
        }
        mainJars.removeAll(shouldStrip)
        unitTestJars.removeAll(shouldStrip)
        androidTestJars.removeAll(shouldStrip)
        unitTestJars.removeAll(mainJars)
        androidTestJars.removeAll(mainJars)
    }

    private fun materializeGenerated(
        execRoot: Path,
        generatedRoot: Path,
        modules: List<ModuleModel>,
    ) {
        val target = generatedRoot.toAbsolutePath().normalize()
        val parent = requireNotNull(target.parent) { "Generated root has no parent: $target" }
        Files.createDirectories(parent)
        val stagingDir = Files.createTempDirectory(parent, ".generated-tmp-")
        var backupDir: Path? = null
        try {
            for (mod in modules) {
                val modGen = stagingDir.resolve(mod.pkg)
                unpackSrcjars(execRoot, mod.srcjars, modGen.resolve("src"))
                unpackSrcjars(execRoot, mod.unitTestSrcjars, modGen.resolve("testSrc"))
                unpackSrcjars(execRoot, mod.androidTestSrcjars, modGen.resolve("androidTestSrc"))
                copyGenResDirs(execRoot, mod.genResDirs, modGen.resolve("res"))
            }
            if (Files.exists(target)) {
                val oldDir = parent.resolve(".generated-old-${UUID.randomUUID()}")
                moveDirectory(target, oldDir)
                backupDir = oldDir
            }
            try {
                moveDirectory(stagingDir, target)
            } catch (t: Throwable) {
                backupDir?.let { oldDir ->
                    if (!Files.exists(target) && Files.exists(oldDir)) {
                        runCatching { moveDirectory(oldDir, target) }
                    }
                }
                throw t
            }
            backupDir?.toFile()?.deleteRecursively()
        } finally {
            if (Files.exists(stagingDir)) {
                stagingDir.toFile().deleteRecursively()
            }
        }
    }

    private fun moveDirectory(src: Path, dst: Path) {
        try {
            Files.move(src, dst, StandardCopyOption.ATOMIC_MOVE)
        } catch (_: AtomicMoveNotSupportedException) {
            Files.move(src, dst)
        }
    }

    private fun unpackSrcjars(execRoot: Path, srcjars: List<String>, destDir: Path) {
        if (srcjars.isEmpty()) return
        Files.createDirectories(destDir)
        for (rel in srcjars) {
            val jarPath = execRoot.resolve(rel)
            if (!Files.isRegularFile(jarPath)) continue
            ZipFile(jarPath.toFile()).use { zf ->
                for (entry in zf.entries().asIterator()) {
                    if (entry.isDirectory) continue
                    val name = entry.name
                    if (!name.endsWith(".kt") && !name.endsWith(".java")) continue
                    val target = destDir.resolve(name).normalize()
                    require(target.startsWith(destDir)) { "Refusing zip slip entry: $name" }
                    Files.createDirectories(target.parent)
                    zf.getInputStream(entry).use { Files.write(target, it.readAllBytes()) }
                }
            }
        }
    }

    private fun copyGenResDirs(execRoot: Path, genResDirs: List<String>, destDir: Path) {
        if (genResDirs.isEmpty()) return
        for (rel in genResDirs) {
            val srcDir = execRoot.resolve(rel)
            if (!Files.isDirectory(srcDir)) continue
            Files.walk(srcDir).use { stream ->
                stream.filter(Files::isRegularFile).forEach { file ->
                    val target = destDir.resolve(srcDir.relativize(file))
                    Files.createDirectories(target.parent)
                    Files.copy(file, target, StandardCopyOption.REPLACE_EXISTING)
                }
            }
        }
    }

    private fun toGradlePath(pkg: String): String {
        val segments = pkg.split('/').filter { it.isNotEmpty() && it != "kotlin" }
        return ":" + segments.joinToString(":")
    }

    private fun packageOfLabel(label: String): String? {
        val after = label.substringAfter("//", "")
        if (after.isEmpty()) return null
        return after.substringBefore(":").takeIf { it.isNotEmpty() }
    }

    private fun selectNamespace(pkg: String, group: List<TargetInfo>): String {
        val explicit = group
            .map { it.customPackage }
            .filter {
                it.isNotEmpty() &&
                    !it.endsWith(".impl") &&
                    !it.endsWith(".api") &&
                    !it.endsWith(".lib") &&
                    !it.endsWith(".generated_manifest") &&
                    !it.endsWith(".test")
            }
            .minByOrNull { it.length }
        if (explicit != null) return explicit
        val fallback = group.map { it.customPackage }.firstOrNull { it.isNotEmpty() }
        if (fallback != null) {
            return fallback
                .removeSuffix(".impl")
                .removeSuffix(".api")
                .removeSuffix(".lib")
        }
        return "ide." + pkg.replace('/', '.').replace('-', '_')
    }

    private fun sourceRootOf(relPath: String): String? {
        val markers = listOf(
            "/src/main/kotlin/",
            "/src/main/java/",
            "/src/test/kotlin/",
            "/src/test/java/",
            "/src/androidTest/kotlin/",
            "/src/androidTest/java/",
        )
        for (marker in markers) {
            val idx = relPath.indexOf(marker)
            if (idx >= 0) return relPath.substring(0, idx + marker.length - 1)
        }
        return null
    }

    internal fun runCapture(dir: File, env: Map<String, String>, cmd: List<String>): String {
        val proc = ProcessBuilder(cmd)
            .directory(dir)
            .apply { environment().putAll(env) }
            .redirectErrorStream(false)
            .start()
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
}

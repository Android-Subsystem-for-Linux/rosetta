package buildbridge

import com.google.gson.Gson
import com.google.gson.GsonBuilder
import com.google.gson.JsonParser
import com.google.gson.annotations.SerializedName
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.URI
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import java.util.TreeMap
import java.util.TreeSet
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream
import org.gradle.api.GradleException
import org.gradle.api.initialization.Settings
import org.gradle.api.logging.Logging

/**
 * Runs the Bazel IDE Aspect to discover all Kotlin/Android modules, unpacks generated `.srcjar`s
 * and generated resources under `.ide/generated/`, and caches the resolved model in
 * `.ide/sync-model.json` so non-sync build invocations skip aspect re-evaluation.
 */
internal object BazelIdeSync {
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
        @SerializedName("own_jars") val ownJars: List<String> = emptyList(),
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
        val ownJars: List<String> = emptyList(),
        val projectDeps: List<String>,
        val testProjectDeps: List<String>,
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
        val bepFile = Files.createTempFile("bazel-ide-sync-bep-", ".json")
        try {
            val cmd = buildList {
                add(bazelExe.absolutePath)
                add("build")
                add("--aspects=${ext.aspect}")
                add("--output_groups=ide_info,ide_artifacts")
                add("--remote_download_toplevel")
                add("--build_event_json_file=$bepFile")
                addAll(ext.ideTargets)
            }
            logger.lifecycle(
                "Syncing IDE model via Bazel aspect (${ext.ideTargets.size} targets)...",
            )
            val proc = ProcessBuilder(cmd)
                .directory(workspaceDir)
                .apply { environment().putAll(env) }
                .inheritIO()
                .start()
            val rc = proc.waitFor()
            if (rc != 0) {
                throw GradleException("Bazel IDE aspect sync failed with exit code $rc")
            }
            val found = parseBepFiles(bepFile, execRoot, ".ide-info.json")
            if (found.isEmpty()) {
                throw GradleException("Bazel IDE aspect produced zero .ide-info.json descriptors")
            }
            return found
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
                val obj = elem.asJsonObject
                val name = obj.get("name")?.asString ?: continue
                if (!name.endsWith(suffix)) continue
                val uri = obj.get("uri")?.asString
                val path = if (uri != null && uri.startsWith("file://")) {
                    Path.of(URI.create(uri))
                } else {
                    val prefixes = obj.getAsJsonArray("pathPrefix")
                        ?.map { it.asString }
                        .orEmpty()
                    execRoot.resolve((prefixes + name).joinToString("/"))
                }
                if (Files.isRegularFile(path)) {
                    found.add(path.toAbsolutePath().normalize().toString())
                }
            }
        }
        return found.map(Path::of)
    }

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
        return byPkg.map { (pkg, group) ->
            buildModuleModel(pkg, group, includedPkgs, globalJarToCoord, appPackage)
        }
    }

    private class SourceBucket {
        val srcDirs = TreeSet<String>()
        val jars = TreeSet<String>()
        val mavenCoords = TreeSet<String>()

        fun add(roots: List<String>, target: TargetInfo) {
            srcDirs.addAll(roots)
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
        globalJarToCoord: Map<String, String>,
        appPackage: String,
    ): ModuleModel {
        val isApp = pkg == appPackage
        val isAndroid = isApp || group.any { it.isAndroid }
        val main = SourceBucket()
        val unitTest = SourceBucket()
        val androidTest = SourceBucket()
        val resDirs = TreeSet<String>()
        val genResDirs = TreeSet<String>()
        val srcjars = TreeSet<String>()
        val ownJars = TreeSet<String>()
        val projectDeps = TreeSet<String>()
        val testProjectDeps = TreeSet<String>()
        var manifest = ""

        for (t in group) {
            resDirs.addAll(t.resDirs)
            genResDirs.addAll(t.genResDirs)
            if (t.manifest.isNotEmpty() && manifest.isEmpty()) manifest = t.manifest
            val depPkgs = t.directDeps.mapNotNull(::packageOfLabel)
                .filter { it != pkg && it in includedPkgs }
            val roots = t.srcs.mapNotNull(::sourceRootOf)
            when {
                !t.isTestOnly -> {
                    srcjars.addAll(t.srcjars)
                    ownJars.addAll(t.ownJars)
                    projectDeps.addAll(depPkgs)
                    main.add(roots, t)
                }

                roots.any { it.contains("/src/androidTest/") } -> {
                    testProjectDeps.addAll(depPkgs)
                    androidTest.add(roots, t)
                }

                else -> {
                    testProjectDeps.addAll(depPkgs)
                    unitTest.add(roots, t)
                }
            }
        }

        main.promoteMappedJars(globalJarToCoord)
        unitTest.promoteMappedJars(globalJarToCoord)
        androidTest.promoteMappedJars(globalJarToCoord)
        pruneCompileJars(includedPkgs, isAndroid, main.jars, unitTest.jars, androidTest.jars)
        unitTest.mavenCoords.removeAll(main.mavenCoords)
        androidTest.mavenCoords.removeAll(main.mavenCoords)
        testProjectDeps.removeAll(projectDeps)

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
            srcjars = srcjars.toList(),
            ownJars = ownJars.toList(),
            projectDeps = projectDeps.map(::toGradlePath),
            testProjectDeps = testProjectDeps.map(::toGradlePath),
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
        if (Files.exists(generatedRoot)) {
            generatedRoot.toFile().deleteRecursively()
        }
        for (mod in modules) {
            val modGen = generatedRoot.resolve(mod.pkg)
            val (aidlSrcjars, otherSrcjars) = mod.srcjars.partition { it.endsWith("_aidl.srcjar") }
            unpackSrcjars(execRoot, otherSrcjars, modGen.resolve("src"))
            packAidlClassesJar(execRoot, aidlSrcjars, mod.ownJars, modGen.resolve("aidl.jar"))
            copyGenResDirs(execRoot, mod.genResDirs, modGen.resolve("res"))
        }
    }

    /**
     * Extracts compiled AIDL `.class` files from this module's Bazel `own_jars` into `aidl.jar`
     * instead of unpacking `*_aidl.srcjar` as editable `.java` sources (whose Java editor
     * highlighting fails against Kotlin Light Classes for generic/Parcelize `CREATOR` fields).
     */
    private fun packAidlClassesJar(
        execRoot: Path,
        aidlSrcjars: List<String>,
        ownJars: List<String>,
        destJar: Path,
    ) {
        if (aidlSrcjars.isEmpty() || ownJars.isEmpty()) return
        val aidlClasses = LinkedHashSet<String>()
        for (rel in aidlSrcjars) {
            val srcjar = execRoot.resolve(rel)
            if (!Files.isRegularFile(srcjar)) continue
            ZipFile(srcjar.toFile()).use { zf ->
                for (entry in zf.entries().asIterator()) {
                    if (!entry.isDirectory && entry.name.endsWith(".java")) {
                        aidlClasses.add(entry.name.removeSuffix(".java"))
                    }
                }
            }
        }
        if (aidlClasses.isEmpty()) return

        val matched = LinkedHashMap<String, ByteArray>()
        for (rel in ownJars) {
            val jarPath = execRoot.resolve(rel)
            if (!Files.isRegularFile(jarPath)) continue
            ZipFile(jarPath.toFile()).use { zf ->
                for (entry in zf.entries().asIterator()) {
                    if (entry.isDirectory || !entry.name.endsWith(".class")) continue
                    val name = entry.name
                    val topLevel = name.removeSuffix(".class").substringBefore('$')
                    if (topLevel in aidlClasses && name !in matched) {
                        matched[name] = zf.getInputStream(entry).use { it.readAllBytes() }
                    }
                }
            }
        }
        if (matched.isEmpty()) return

        Files.createDirectories(destJar.parent)
        ZipOutputStream(Files.newOutputStream(destJar)).use { zos ->
            for ((name, bytes) in matched) {
                zos.putNextEntry(ZipEntry(name))
                zos.write(bytes)
                zos.closeEntry()
            }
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

    private fun toGradlePath(pkg: String): String = ":" + pkg.replace('/', ':')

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

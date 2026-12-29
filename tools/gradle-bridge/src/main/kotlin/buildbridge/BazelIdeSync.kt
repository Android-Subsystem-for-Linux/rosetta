package buildbridge

import com.google.gson.Gson
import com.google.gson.GsonBuilder
import com.google.gson.annotations.SerializedName
import java.io.File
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
import org.gradle.api.logging.Logging

/**
 * Discovers all Kotlin/Java/Android targets via `bazel query`, runs the Bazel IDE Aspect to
 * resolve module metadata, unpacks generated `.srcjar`s and generated resources under
 * `.ide/generated/`, and caches the resolved model in `.ide/sync-model.json` so non-sync build
 * invocations skip aspect re-evaluation.
 */
internal object BazelIdeSync {
    private val logger = Logging.getLogger(BazelIdeSync::class.java)
    private val gson: Gson = GsonBuilder().setPrettyPrinting().create()

    private const val SOURCE_RULE_KINDS =
        "kt_android_library|kt_jvm_library|kt_jvm_test|kt_jvm_binary|" +
            "android_library|java_library|java_test|java_binary"
    private const val SRCJAR_RULE_KINDS = "hilt_compile_components"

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
        @SerializedName("prebuilt_jars") val prebuiltJars: List<String> = emptyList(),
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
            BazelExec.runCapture(
                workspaceDir,
                env,
                listOf(bazelExe.absolutePath, "info", "execution_root"),
            ).trim(),
        )
        val infoFiles = queryAspectInfoFiles(workspaceDir, env, bazelExe, execRoot, ext)
        val targets = infoFiles.map { path ->
            gson.fromJson(Files.readString(path, StandardCharsets.UTF_8), TargetInfo::class.java)
        }
        val modules = aggregateModules(targets, ext.appPackage)
        validateParentDirectories(workspaceDir, modules)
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

    private fun discoverIdeTargets(
        workspaceDir: File,
        env: Map<String, String>,
        bazelExe: File,
        scopes: List<String>,
    ): List<String> {
        require(scopes.isNotEmpty()) { "bazelIde.ideTargetScopes must not be empty" }
        val scopeExpr = scopes.joinToString(" + ")
        val query = """
            (
              attr("srcs", "\[.+]", kind("^($SOURCE_RULE_KINDS) rule$", $scopeExpr))
              union
              kind("^($SRCJAR_RULE_KINDS) rule$", $scopeExpr)
            )
            except attr("tags", "\b(manual|no-ide)\b", $scopeExpr)
        """.trimIndent()
        val queryFile = Files.createTempFile("bazel-ide-query-", ".txt")
        try {
            Files.writeString(queryFile, query, StandardCharsets.UTF_8)
            val output = BazelExec.runCapture(
                workspaceDir,
                env,
                listOf(
                    bazelExe.absolutePath,
                    "query",
                    "--output=label",
                    "--query_file=$queryFile",
                ),
            )
            return output.lineSequence()
                .map(String::trim)
                .filter { it.isNotEmpty() }
                .sorted()
                .distinct()
                .toList()
        } finally {
            Files.deleteIfExists(queryFile)
        }
    }

    private fun queryAspectInfoFiles(
        workspaceDir: File,
        env: Map<String, String>,
        bazelExe: File,
        execRoot: Path,
        ext: BazelIdeExtension,
    ): List<Path> {
        val discoveredTargets = discoverIdeTargets(
            workspaceDir,
            env,
            bazelExe,
            ext.ideTargetScopes,
        )
        if (discoveredTargets.isEmpty()) {
            throw GradleException(
                "Bazel IDE target query found zero targets in ${ext.ideTargetScopes}",
            )
        }
        val targetPatternFile = Files.createTempFile("bazel-ide-targets-", ".txt")
        try {
            Files.writeString(
                targetPatternFile,
                discoveredTargets.joinToString("\n", postfix = "\n"),
                StandardCharsets.UTF_8,
            )
            val extraArgs = listOf(
                "--aspects=${ext.aspect}",
                "--output_groups=ide_info,ide_artifacts",
                "--target_pattern_file=$targetPatternFile",
            )
            logger.lifecycle(
                "Syncing IDE model via Bazel aspect (${discoveredTargets.size} discovered targets)...",
            )
            val found = BazelExec.runBazelBuildWithBep(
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
                throw GradleException(
                    "Bazel IDE aspect produced zero .ide-info.json descriptors",
                )
            }
            return found
        } finally {
            Files.deleteIfExists(targetPatternFile)
        }
    }

    fun aggregateModules(targets: List<TargetInfo>, appPackage: String): List<ModuleModel> {
        val globalJarToCoord = HashMap<String, String>()
        val globalPrebuiltJars = HashSet<String>()
        for (t in targets) {
            globalJarToCoord.putAll(t.mavenJarCoords)
            globalPrebuiltJars.addAll(t.prebuiltJars)
        }
        val byPkg = TreeMap<String, MutableList<TargetInfo>>()
        for (t in targets) {
            if (t.pkg.isEmpty()) continue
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
                globalPrebuiltJars = globalPrebuiltJars,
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
        globalPrebuiltJars: Set<String>,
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
        pruneCompileJars(
            includedPkgs,
            globalPrebuiltJars,
            isAndroid,
            main.jars,
            unitTest.jars,
            androidTest.jars,
        )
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
        prebuiltJars: Set<String>,
        isAndroid: Boolean,
        mainJars: MutableSet<String>,
        unitTestJars: MutableSet<String>,
        androidTestJars: MutableSet<String>,
    ) {
        val stripPrefixes = includedPkgs.map { "/bin/$it/" }
        val shouldStrip: (String) -> Boolean = { jar ->
            val isAndroidSdkJar =
                isAndroid && jar.endsWith("/android.jar") && jar.contains("/platforms/android-")
            jar !in prebuiltJars && (stripPrefixes.any { jar.contains(it) } || isAndroidSdkJar)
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

    fun validateParentDirectories(workspaceDir: File, modules: List<ModuleModel>) {
        val explicitPaths = modules.mapTo(HashSet()) { it.gradlePath }
        val missing = LinkedHashMap<String, MutableList<String>>()
        for (mod in modules) {
            val segments = mod.gradlePath.trimStart(':').split(':').filter { it.isNotEmpty() }
            for (i in 1 until segments.size) {
                val parentGradlePath = ":" + segments.subList(0, i).joinToString(":")
                if (parentGradlePath in explicitPaths) continue
                val parentRelDir = segments.subList(0, i).joinToString("/")
                if (!File(workspaceDir, parentRelDir).isDirectory) {
                    missing.computeIfAbsent(parentRelDir) { mutableListOf() }.add(
                        "${mod.pkg} (${mod.gradlePath})",
                    )
                }
            }
        }
        require(missing.isEmpty()) {
            val details = missing.entries.joinToString("; ") { (dir, mods) ->
                "missing intermediate directory '$dir' required by ${mods.joinToString(", ")}"
            }
            "Gradle 9 requires existing directories for all intermediate projects: $details"
        }
    }

    fun toGradlePath(pkg: String): String {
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
}

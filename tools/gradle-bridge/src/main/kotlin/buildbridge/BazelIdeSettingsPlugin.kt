package buildbridge

import com.android.build.api.dsl.ApplicationExtension
import com.android.build.api.dsl.CommonExtension
import com.android.build.api.dsl.LibraryExtension
import java.io.File
import java.net.URI
import org.gradle.api.Action
import org.gradle.api.JavaVersion
import org.gradle.api.Plugin
import org.gradle.api.Project
import org.gradle.api.artifacts.ExternalModuleDependency
import org.gradle.api.artifacts.repositories.MavenArtifactRepository
import org.gradle.api.initialization.Settings
import org.gradle.api.plugins.JavaPluginExtension
import org.gradle.kotlin.dsl.configure
import org.gradle.plugins.ide.idea.model.IdeaModel
import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.dsl.KotlinJvmProjectExtension

/**
 * Gradle Settings plugin that presents a Bazel-built repository to Android Studio as a native
 * multi-module Gradle project (with zero per-module `build.gradle.kts` files) while delegating
 * APK compilation and packaging completely to Bazel.
 */
class BazelIdeSettingsPlugin : Plugin<Settings> {
    override fun apply(settings: Settings) {
        val callback = Action<BazelIdeExtension> {
            applyConfiguration(settings, this)
        }
        settings.extensions.create("bazelIde", BazelIdeExtension::class.java, callback)
    }

    private fun applyConfiguration(settings: Settings, ext: BazelIdeExtension) {
        val workspaceDir = settings.rootDir
        val versions = AndroidVersions.load(File(workspaceDir, ext.versionsFile))
        val appVersion = AppVersion.load(File(workspaceDir, ext.appVersionFile))
        val bazelExe = BazelBootstrap.resolve(settings, workspaceDir)
        val syncModel = BazelIdeSync.syncOrLoad(settings, workspaceDir, bazelExe, versions, ext)
        val modulesByPath = syncModel.modules.associateBy { it.gradlePath }
        val execRoot = File(syncModel.execRoot)

        for (mod in syncModel.modules) {
            settings.include(mod.gradlePath)
            settings.project(mod.gradlePath).projectDir = File(workspaceDir, mod.pkg)
        }

        registerMavenRepositories(settings, syncModel.mavenRepos)

        settings.gradle.beforeProject {
            val buildSubDir = if (path == ":") "root" else path.trimStart(':').replace(':', '.')
            layout.buildDirectory.set(File(workspaceDir, ".ide/build/$buildSubDir"))

            if (path == ":") {
                configureRootExcludes(this, workspaceDir)
                registerRootTasks(this, workspaceDir, bazelExe, versions, ext)
                return@beforeProject
            }
            val mod = modulesByPath[path] ?: return@beforeProject
            configureModule(this, workspaceDir, execRoot, bazelExe, versions, appVersion, ext, mod)
        }
    }

    private fun configureRootExcludes(rootProject: Project, workspaceDir: File) {
        rootProject.pluginManager.apply("idea")
        rootProject.extensions.configure<IdeaModel> {
            module {
                val extraExcludes = buildSet {
                    add(File(workspaceDir, "bazel-bin"))
                    add(File(workspaceDir, "bazel-out"))
                    add(File(workspaceDir, "bazel-testlogs"))
                    add(File(workspaceDir, "bazel-${workspaceDir.name}"))
                    workspaceDir.listFiles { f -> f.name.startsWith("bazel-") }
                        ?.let(::addAll)
                    for (rel in ROOT_EXCLUDED_DIRS) {
                        add(File(workspaceDir, rel))
                    }
                }
                excludeDirs = excludeDirs + extraExcludes
            }
        }
    }

    private fun registerRootTasks(
        rootProject: Project,
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        ext: BazelIdeExtension,
    ) {
        rootProject.tasks.register("bazelSync") {
            group = "bazel"
            description = "Re-runs the Bazel IDE aspect and refreshes .ide/generated/."
            doLast {
                BazelIdeSync.runAspectSync(workspaceDir, bazelExe, versions, ext)
            }
        }
    }

    private fun configureModule(
        project: Project,
        workspaceDir: File,
        execRoot: File,
        bazelExe: File,
        versions: AndroidVersions,
        appVersion: AppVersion,
        ext: BazelIdeExtension,
        mod: BazelIdeSync.ModuleModel,
    ) {
        applyPlugins(project, mod)

        val genRoot = File(workspaceDir, ".ide/generated/${mod.pkg}")
        val genSrcDir = File(genRoot, "src")
        val genTestSrcDir = File(genRoot, "testSrc")
        val genAndroidTestSrcDir = File(genRoot, "androidTestSrc")
        val genResDir = File(genRoot, "res")
        val mainDirs = mod.mainSrcDirs.map { File(workspaceDir, it) } +
            if (genSrcDir.isDirectory) listOf(genSrcDir) else emptyList()
        val unitTestDirs = mod.unitTestSrcDirs.map { File(workspaceDir, it) } +
            if (genTestSrcDir.isDirectory) listOf(genTestSrcDir) else emptyList()
        val androidTestDirs = mod.androidTestSrcDirs.map { File(workspaceDir, it) } +
            if (genAndroidTestSrcDir.isDirectory) listOf(genAndroidTestSrcDir) else emptyList()
        val resDirs = mod.resDirs.map { File(workspaceDir, it) } +
            if (genResDir.isDirectory) listOf(genResDir) else emptyList()

        when {
            mod.isApp -> configureAndroidApp(
                project,
                workspaceDir,
                bazelExe,
                versions,
                appVersion,
                ext,
                mod,
                mainDirs,
                unitTestDirs,
                androidTestDirs,
                resDirs,
            )

            mod.isAndroid -> configureAndroidLibrary(
                project,
                workspaceDir,
                versions,
                mod,
                mainDirs,
                unitTestDirs,
                androidTestDirs,
                resDirs,
            )

            else -> configureJvmLibrary(project, mainDirs, unitTestDirs)
        }

        configureDependencies(project, execRoot, mod)
    }

    private fun applyPlugins(project: Project, mod: BazelIdeSync.ModuleModel) {
        when {
            mod.isApp -> project.pluginManager.apply("com.android.application")

            mod.isAndroid -> project.pluginManager.apply("com.android.library")

            else -> {
                project.pluginManager.apply("java-library")
                project.pluginManager.apply("org.jetbrains.kotlin.jvm")
            }
        }
        if (mod.enableCompose) {
            project.pluginManager.apply("org.jetbrains.kotlin.plugin.compose")
        }
        if (mod.enableSerialization) {
            project.pluginManager.apply("org.jetbrains.kotlin.plugin.serialization")
        }
        if (mod.enableParcelize && mod.isAndroid) {
            project.pluginManager.apply("org.jetbrains.kotlin.plugin.parcelize")
        }
    }

    private fun configureAndroidApp(
        project: Project,
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        appVersion: AppVersion,
        ext: BazelIdeExtension,
        mod: BazelIdeSync.ModuleModel,
        mainDirs: List<File>,
        unitTestDirs: List<File>,
        androidTestDirs: List<File>,
        resDirs: List<File>,
    ) {
        project.extensions.configure<ApplicationExtension> {
            namespace = mod.namespace
            defaultConfig {
                if (ext.applicationId.isNotEmpty()) applicationId = ext.applicationId
                minSdk = versions.minSdk
                targetSdk = versions.targetSdk
                versionCode = appVersion.versionCode
                versionName = appVersion.versionName
                testInstrumentationRunner = ext.testInstrumentationRunner
            }
            configureCommonAndroid(
                this,
                workspaceDir,
                versions,
                mod,
                mainDirs,
                unitTestDirs,
                androidTestDirs,
                resDirs,
            )
        }
        BazelArtifactWiring.wire(project, workspaceDir, bazelExe, versions, appVersion, ext)
    }

    private fun configureAndroidLibrary(
        project: Project,
        workspaceDir: File,
        versions: AndroidVersions,
        mod: BazelIdeSync.ModuleModel,
        mainDirs: List<File>,
        unitTestDirs: List<File>,
        androidTestDirs: List<File>,
        resDirs: List<File>,
    ) {
        project.extensions.configure<LibraryExtension> {
            namespace = mod.namespace
            defaultConfig {
                minSdk = versions.minSdk
            }
            configureCommonAndroid(
                this,
                workspaceDir,
                versions,
                mod,
                mainDirs,
                unitTestDirs,
                androidTestDirs,
                resDirs,
            )
        }
    }

    private fun configureCommonAndroid(
        ext: CommonExtension,
        workspaceDir: File,
        versions: AndroidVersions,
        mod: BazelIdeSync.ModuleModel,
        mainDirs: List<File>,
        unitTestDirs: List<File>,
        androidTestDirs: List<File>,
        resDirs: List<File>,
    ) {
        ext.compileSdk = versions.compileSdk
        if (versions.compileSdkMinor != null) {
            ext.compileSdkMinor = versions.compileSdkMinor
        }
        ext.compileOptions.apply {
            sourceCompatibility = JavaVersion.VERSION_17
            targetCompatibility = JavaVersion.VERSION_17
        }
        if (mod.enableCompose) {
            ext.buildFeatures.compose = true
        }
        ext.sourceSets.named("main") {
            if (mod.manifest.isNotEmpty()) {
                manifest.srcFile(File(workspaceDir, mod.manifest))
            }
            if (resDirs.isNotEmpty()) {
                res.directories.clear()
                resDirs.forEach { dir -> res.directories.add(dir.absolutePath) }
            }
        }
        resetSourceSet(ext, "main", mainDirs)
        resetSourceSet(ext, "test", unitTestDirs)
        resetSourceSet(ext, "androidTest", androidTestDirs)
    }

    private fun resetSourceSet(ext: CommonExtension, name: String, dirs: List<File>) {
        ext.sourceSets.named(name) {
            java.directories.clear()
            kotlin.directories.clear()
            dirs.forEach { dir ->
                java.directories.add(dir.absolutePath)
                kotlin.directories.add(dir.absolutePath)
            }
        }
    }

    private fun configureJvmLibrary(
        project: Project,
        mainDirs: List<File>,
        unitTestDirs: List<File>,
    ) {
        project.extensions.configure<JavaPluginExtension> {
            sourceCompatibility = JavaVersion.VERSION_17
            targetCompatibility = JavaVersion.VERSION_17
            sourceSets.named("main") { java.setSrcDirs(mainDirs) }
            sourceSets.named("test") { java.setSrcDirs(unitTestDirs) }
        }
        project.extensions.configure<KotlinJvmProjectExtension> {
            compilerOptions { jvmTarget.set(JvmTarget.JVM_17) }
            sourceSets.named("main") { kotlin.setSrcDirs(mainDirs) }
            sourceSets.named("test") { kotlin.setSrcDirs(unitTestDirs) }
        }
    }

    private fun configureDependencies(
        project: Project,
        execRoot: File,
        mod: BazelIdeSync.ModuleModel,
    ) {
        val depConfig = if (mod.isApp) "implementation" else "api"
        mod.projectDeps.forEach { depPath ->
            project.dependencies.add(
                depConfig,
                project.dependencies.project(mapOf("path" to depPath)),
            )
        }
        mod.testProjectDeps.forEach { depPath ->
            project.dependencies.add(
                "testImplementation",
                project.dependencies.project(mapOf("path" to depPath)),
            )
        }
        if (mod.isAndroid) {
            mod.androidTestProjectDeps.forEach { depPath ->
                project.dependencies.add(
                    "androidTestImplementation",
                    project.dependencies.project(mapOf("path" to depPath)),
                )
            }
        }

        addMavenDeps(project, "implementation", mod.mavenCoords)
        addMavenDeps(project, "testImplementation", mod.unitTestMavenCoords)
        if (mod.isAndroid) {
            addMavenDeps(project, "androidTestImplementation", mod.androidTestMavenCoords)
        }

        val mainJars = mod.compileJars.map { File(execRoot, it) }.filter(File::isFile)
        if (mainJars.isNotEmpty()) {
            project.dependencies.add("implementation", project.files(mainJars))
        }
        val unitTestJars = mod.unitTestCompileJars.map { File(execRoot, it) }.filter(File::isFile)
        if (unitTestJars.isNotEmpty()) {
            project.dependencies.add("testImplementation", project.files(unitTestJars))
        }
        if (mod.isAndroid) {
            val androidTestJars = mod.androidTestCompileJars
                .map { File(execRoot, it) }
                .filter(File::isFile)
            if (androidTestJars.isNotEmpty()) {
                project.dependencies.add(
                    "androidTestImplementation",
                    project.files(androidTestJars),
                )
            }
        }
    }

    private fun registerMavenRepositories(settings: Settings, mavenRepos: List<String>) {
        if (mavenRepos.isEmpty()) return
        settings.gradle.settingsEvaluated {
            val repos = settings.dependencyResolutionManagement.repositories
            val existing = repos
                .filterIsInstance<MavenArtifactRepository>()
                .map { it.url.toString().trimEnd('/') }
                .toSet()
            val hasGoogle = existing.any {
                it == "https://dl.google.com/dl/android/maven2" ||
                    it == "https://maven.google.com"
            }
            val hasMavenCentral = existing.any {
                it == "https://repo.maven.apache.org/maven2" ||
                    it == "https://repo1.maven.org/maven2"
            }
            for (repoUrl in mavenRepos) {
                val normalized = repoUrl.trimEnd('/')
                if (normalized in existing) continue
                if (hasGoogle && normalized == "https://maven.google.com") continue
                if (hasMavenCentral && normalized == "https://repo1.maven.org/maven2") continue
                repos.maven { url = URI.create(repoUrl) }
            }
        }
    }

    private fun addMavenDeps(project: Project, configName: String, coords: List<String>) {
        for (normalized in coords.map { it.removeSuffix("@aar") }.distinct()) {
            val dep = project.dependencies.create(normalized) as ExternalModuleDependency
            dep.isTransitive = false
            project.dependencies.add(configName, dep)
        }
    }

    private companion object {
        val ROOT_EXCLUDED_DIRS = listOf(
            ".buildcache",
            ".cargo-home",
            ".gopath",
            ".ide/build",
            ".kotlin",
            ".tools",
            "3rdparty",
            "build",
            "target",
            "tests/build",
        )
    }
}

package buildbridge

import com.android.build.api.artifact.SingleArtifact
import com.android.build.api.dsl.ApplicationExtension
import com.android.build.api.dsl.CommonExtension
import com.android.build.api.dsl.LibraryExtension
import com.android.build.api.variant.ApplicationAndroidComponentsExtension
import com.android.build.gradle.internal.tasks.ListingFileRedirectTask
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
import org.gradle.kotlin.dsl.register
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
            val buildSubDir = if (path == ":") "root" else path.trimStart(':').replace(':', '/')
            layout.buildDirectory.set(File(workspaceDir, ".ide/build/$buildSubDir"))

            if (path == ":") {
                registerRootTasks(this, workspaceDir, bazelExe, versions, ext)
                return@beforeProject
            }
            val mod = modulesByPath[path] ?: return@beforeProject
            configureModule(this, workspaceDir, execRoot, bazelExe, versions, ext, mod)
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
        ext: BazelIdeExtension,
        mod: BazelIdeSync.ModuleModel,
    ) {
        applyPlugins(project, mod)

        val genRoot = File(workspaceDir, ".ide/generated/${mod.pkg}")
        val genSrcDir = File(genRoot, "src")
        val genResDir = File(genRoot, "res")
        val mainDirs = mod.mainSrcDirs.map { File(workspaceDir, it) } +
            if (genSrcDir.isDirectory) listOf(genSrcDir) else emptyList()
        val unitTestDirs = mod.unitTestSrcDirs.map { File(workspaceDir, it) }
        val androidTestDirs = mod.androidTestSrcDirs.map { File(workspaceDir, it) }
        val resDirs = mod.resDirs.map { File(workspaceDir, it) } +
            if (genResDir.isDirectory) listOf(genResDir) else emptyList()

        when {
            mod.isApp -> configureAndroidApp(
                project,
                workspaceDir,
                bazelExe,
                versions,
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
        ext: BazelIdeExtension,
        mod: BazelIdeSync.ModuleModel,
        mainDirs: List<File>,
        unitTestDirs: List<File>,
        androidTestDirs: List<File>,
        resDirs: List<File>,
    ) {
        project.extensions.configure<ApplicationExtension> {
            namespace = mod.namespace
            compileSdk = versions.compileSdk
            compileSdkMinor = versions.compileSdkMinor
            defaultConfig {
                if (ext.applicationId.isNotEmpty()) applicationId = ext.applicationId
                minSdk = versions.minSdk
                targetSdk = versions.targetSdk
                versionCode = 1
                versionName = "1.0"
                testInstrumentationRunner = ext.testInstrumentationRunner
            }
            configureCommonAndroid(
                this,
                workspaceDir,
                mod,
                mainDirs,
                unitTestDirs,
                androidTestDirs,
                resDirs,
            )
        }
        wireBazelApkOverrides(project, workspaceDir, bazelExe, versions, ext)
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
            compileSdk = versions.compileSdk
            compileSdkMinor = versions.compileSdkMinor
            defaultConfig {
                minSdk = versions.minSdk
            }
            configureCommonAndroid(
                this,
                workspaceDir,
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
        mod: BazelIdeSync.ModuleModel,
        mainDirs: List<File>,
        unitTestDirs: List<File>,
        androidTestDirs: List<File>,
        resDirs: List<File>,
    ) {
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
            if (mainDirs.isNotEmpty()) {
                java.directories.clear()
                kotlin.directories.clear()
                mainDirs.forEach { dir ->
                    java.directories.add(dir.absolutePath)
                    kotlin.directories.add(dir.absolutePath)
                }
            }
            if (resDirs.isNotEmpty()) {
                res.directories.clear()
                resDirs.forEach { dir -> res.directories.add(dir.absolutePath) }
            }
        }
        if (unitTestDirs.isNotEmpty()) {
            ext.sourceSets.named("test") {
                java.directories.clear()
                kotlin.directories.clear()
                unitTestDirs.forEach { dir ->
                    java.directories.add(dir.absolutePath)
                    kotlin.directories.add(dir.absolutePath)
                }
            }
        }
        if (androidTestDirs.isNotEmpty()) {
            ext.sourceSets.named("androidTest") {
                java.directories.clear()
                kotlin.directories.clear()
                androidTestDirs.forEach { dir ->
                    java.directories.add(dir.absolutePath)
                    kotlin.directories.add(dir.absolutePath)
                }
            }
        }
    }

    private fun wireBazelApkOverrides(
        project: Project,
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        ext: BazelIdeExtension,
    ) {
        val components = project.extensions.getByType(
            ApplicationAndroidComponentsExtension::class.java,
        )
        components.onVariants { variant ->
            val target = ext.apkTargets[variant.name]
            if (target != null) {
                val cap = variant.name.replaceFirstChar(Char::uppercaseChar)
                val taskProvider = registerBazelApkTask(
                    project = project,
                    workspaceDir = workspaceDir,
                    bazelExe = bazelExe,
                    versions = versions,
                    taskName = "bazelBuild${cap}Apk",
                    bazelTarget = target,
                    appId = variant.applicationId,
                    variantName = variant.name,
                )
                variant.artifacts
                    .use(taskProvider)
                    .wiredWith(BazelBuildApkTask::outputDir)
                    .toCreate(SingleArtifact.APK)
                rewireAssembleToBazel(project, cap, taskProvider)
            }

            val androidTest = variant.androidTest
            val testTarget = androidTest?.let { ext.apkTargets[it.name] }
            if (androidTest != null && testTarget != null) {
                val cap = androidTest.name.replaceFirstChar(Char::uppercaseChar)
                val taskProvider = registerBazelApkTask(
                    project = project,
                    workspaceDir = workspaceDir,
                    bazelExe = bazelExe,
                    versions = versions,
                    taskName = "bazelBuild${cap}Apk",
                    bazelTarget = testTarget,
                    appId = androidTest.applicationId,
                    variantName = androidTest.name,
                )
                androidTest.artifacts
                    .use(taskProvider)
                    .wiredWith(BazelBuildApkTask::outputDir)
                    .toCreate(SingleArtifact.APK)
                rewireAssembleToBazel(project, cap, taskProvider)
            }
        }
    }

    private fun registerBazelApkTask(
        project: Project,
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        taskName: String,
        bazelTarget: String,
        appId: org.gradle.api.provider.Provider<String>,
        variantName: String,
    ) = project.tasks.register<BazelBuildApkTask>(taskName) {
        group = "bazel"
        description = "Builds $variantName APK via Bazel ($bazelTarget)."
        bazelExecutable.set(bazelExe.absolutePath)
        workspaceDirPath.set(workspaceDir.absolutePath)
        this.bazelTarget.set(bazelTarget)
        applicationId.set(appId)
        this.variantName.set(variantName)
        apkFileName.set("${project.name}-$variantName.apk")
        ndkVersion.set(versions.ndkVersion)
        minSdk.set(versions.minSdk)
        redirectFilePath.set("")
    }

    private fun rewireAssembleToBazel(
        project: Project,
        cap: String,
        taskProvider: org.gradle.api.tasks.TaskProvider<BazelBuildApkTask>,
    ) {
        project.gradle.projectsEvaluated {
            val redirectName = "create${cap}ApkListingFileRedirect"
            if (project.tasks.names.contains(redirectName)) {
                val redirectTask = project.tasks
                    .named(redirectName, ListingFileRedirectTask::class.java)
                    .get()
                val redirectTargetPath = redirectTask.redirectFile.get().asFile.absolutePath
                taskProvider.configure { redirectFilePath.set(redirectTargetPath) }
            }
            val assembleName = "assemble$cap"
            if (project.tasks.names.contains(assembleName)) {
                val bazelTask = taskProvider.get()
                bazelTask.setFinalizedBy(emptyList<Any>())
                val assembleTask = project.tasks.named(assembleName).get()
                assembleTask.setDependsOn(listOf(bazelTask))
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
            if (mainDirs.isNotEmpty()) {
                sourceSets.named("main") { java.setSrcDirs(mainDirs) }
            }
            if (unitTestDirs.isNotEmpty()) {
                sourceSets.named("test") { java.setSrcDirs(unitTestDirs) }
            }
        }
        project.extensions.configure<KotlinJvmProjectExtension> {
            compilerOptions { jvmTarget.set(JvmTarget.JVM_17) }
            if (mainDirs.isNotEmpty()) {
                sourceSets.named("main") { kotlin.setSrcDirs(mainDirs) }
            }
            if (unitTestDirs.isNotEmpty()) {
                sourceSets.named("test") { kotlin.setSrcDirs(unitTestDirs) }
            }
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
                .mapNotNull { it.url?.toString()?.trimEnd('/') }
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
        for (rawCoord in coords) {
            val normalized = rawCoord.removeSuffix("@aar")
            val dep = project.dependencies.create(normalized) as ExternalModuleDependency
            dep.isTransitive = false
            project.dependencies.add(configName, dep)
        }
    }
}

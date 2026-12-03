package com.github.rosetta.gradle

import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.Properties
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.Project
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.Optional
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Single Gradle-to-Bazel handoff task: invokes `bazel build` for one or more bundle targets
 * producing deterministic tree/file outputs and syncs them into [outputDirectory] while preserving
 * file timestamps whenever content is unchanged.
 */
abstract class BazelBundleTask @Inject constructor(private val execOps: ExecOperations) :
    DefaultTask() {
    @get:Internal
    abstract val bazelLock: Property<BazelBuildLock>

    @get:Internal
    abstract val localProperties: MapProperty<String, String>

    @get:Internal
    abstract val ambientPath: Property<String>

    @get:Internal
    abstract val androidHome: Property<String>

    @get:Input
    abstract val ndkVersion: Property<String>

    @get:Input
    abstract val workspacePath: Property<String>

    @get:Input
    abstract val targets: ListProperty<String>

    @get:Input
    @get:Optional
    abstract val bazelConfig: Property<String>

    /** Optional destination prefix inside [outputDirectory] when syncing bare files. */
    @get:Input
    @get:Optional
    abstract val targetPrefix: Property<String>

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    init {
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun sync() {
        val bazel = resolveBazel()
        val sdk = resolveSdk()
        val ndk = sdk.resolve("ndk/${ndkVersion.get()}")
        if (!ndk.isDirectory) {
            throw GradleException("Missing Android NDK ${ndkVersion.get()}: $ndk")
        }

        val workspace = File(workspacePath.get())
        val targetList = targets.get()
        if (targetList.isEmpty()) {
            throw GradleException("BazelBundleTask requires at least one Bazel target")
        }

        val buildArgs = mutableListOf(bazel, "build")
        bazelConfig.orNull?.takeIf { it.isNotBlank() }?.let { buildArgs.add("--config=$it") }
        buildArgs.addAll(targetList)

        val env = buildMap {
            put("ANDROID_HOME", sdk.absolutePath)
            put("ANDROID_NDK_HOME", ndk.absolutePath)
            val path = ambientPath.get()
            if (path.isNotEmpty()) put("PATH", path)
        }

        execOps.exec {
            workingDir = workspace
            commandLine(buildArgs)
            environment(env)
        }

        val cqueryOut = ByteArrayOutputStream()
        val cqueryArgs = mutableListOf(bazel, "cquery", "--output=files")
        bazelConfig.orNull?.takeIf { it.isNotBlank() }?.let { cqueryArgs.add("--config=$it") }
        cqueryArgs.add(targetList.joinToString(" + "))

        execOps.exec {
            workingDir = workspace
            commandLine(cqueryArgs)
            environment(env)
            standardOutput = cqueryOut
        }

        val outRoot = outputDirectory.get().asFile
        outRoot.mkdirs()
        val prefix = targetPrefix.orNull?.trim('/')?.takeIf { it.isNotEmpty() }
        val expected = mutableSetOf<File>()

        cqueryOut.toString(Charsets.UTF_8).lineSequence()
            .map { it.trim() }
            .filter { it.isNotEmpty() }
            .forEach { rel ->
                val src = workspace.resolve(rel)
                if (!src.exists()) {
                    throw GradleException("Bazel output missing: $src")
                }
                if (src.isDirectory) {
                    src.walkTopDown().filter { it.isFile }.forEach { file ->
                        val inner = file.relativeTo(src).invariantSeparatorsPath
                        val destRel = if (prefix != null) "$prefix/$inner" else inner
                        val dest = outRoot.resolve(destRel)
                        copyIfChanged(file, dest)
                        expected.add(dest.canonicalFile)
                    }
                } else {
                    val destRel = if (prefix != null) "$prefix/${src.name}" else src.name
                    val dest = outRoot.resolve(destRel)
                    copyIfChanged(src, dest)
                    expected.add(dest.canonicalFile)
                }
            }

        // Remove stale files no longer produced by the Bazel bundle.
        outRoot.walkBottomUp().forEach { entry ->
            if (entry == outRoot) return@forEach
            if (entry.isFile && entry.canonicalFile !in expected) {
                entry.delete()
            } else if (entry.isDirectory && entry.listFiles()?.isEmpty() == true) {
                entry.delete()
            }
        }
    }

    private fun resolveSdk(): File {
        val raw = localProperties.get()["sdk.dir"]?.takeIf { it.isNotBlank() }
            ?: androidHome.orNull?.takeIf { it.isNotBlank() }
            ?: throw GradleException(
                "Android SDK not found: set sdk.dir in local.properties or ANDROID_HOME",
            )
        return File(raw)
    }

    private fun resolveBazel(): String {
        val declared = localProperties.get()["bazel.bin"]?.takeIf { it.isNotBlank() }
        if (declared != null) {
            val file = File(declared)
            if (!file.canExecute()) {
                throw GradleException("bazel.bin is not executable: $declared")
            }
            return file.absolutePath
        }
        val isWindows = File.separatorChar == '\\'
        val candidates = if (isWindows) {
            listOf("bazelisk.exe", "bazel.exe", "bazelisk.cmd", "bazel.cmd")
        } else {
            listOf("bazelisk", "bazel")
        }
        for (dir in ambientPath.get().split(File.pathSeparator)) {
            if (dir.isEmpty()) continue
            for (name in candidates) {
                val bin = File(dir, name)
                if (bin.canExecute()) return bin.absolutePath
            }
        }
        if (!isWindows) {
            val shell = listOf("/bin/zsh", "/bin/sh").firstOrNull { File(it).canExecute() }
            if (shell != null) {
                val out = ByteArrayOutputStream()
                val res = execOps.exec {
                    commandLine(shell, "-lc", "command -v bazelisk || command -v bazel")
                    isIgnoreExitValue = true
                    standardOutput = out
                }
                if (res.exitValue == 0) {
                    val found = out.toString(Charsets.UTF_8).lineSequence()
                        .map { it.trim() }
                        .lastOrNull { it.startsWith("/") && File(it).canExecute() }
                    if (found != null) return found
                }
            }
        }
        throw GradleException(
            "Unable to locate bazelisk or bazel on PATH (or set bazel.bin in local.properties)",
        )
    }

    private fun copyIfChanged(src: File, dest: File) {
        dest.parentFile.mkdirs()
        if (dest.isFile && dest.length() == src.length() && sha256(dest) == sha256(src)) {
            if (!dest.canWrite()) {
                dest.setWritable(true, false)
            }
            if (src.canExecute() != dest.canExecute()) {
                dest.setExecutable(src.canExecute(), false)
            }
            return
        }
        if (dest.exists() && !dest.canWrite()) {
            dest.setWritable(true, false)
        }
        Files.copy(
            src.toPath(),
            dest.toPath(),
            StandardCopyOption.REPLACE_EXISTING,
        )
        // Bazel outputs are 0555/0444; Gradle Sync/Copy downstream tasks require writable inputs.
        dest.setWritable(true, false)
        dest.setExecutable(src.canExecute(), false)
    }

    private fun sha256(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buf = ByteArray(64 * 1024)
        file.inputStream().use { input ->
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                digest.update(buf, 0, n)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    companion object {
        /** Wires Bazel lock, SDK/NDK discovery, and `local.properties` from [project]. */
        fun configure(task: BazelBundleTask, project: Project, workspaceDir: File) {
            val props = Properties()
            listOf(workspaceDir, project.rootDir)
                .distinct()
                .map { it.resolve("local.properties") }
                .filter { it.isFile }
                .forEach { file -> file.reader().use { props.load(it) } }

            val providers = project.providers
            val lock = BazelBuildLock.register(project)
            task.bazelLock.set(lock)
            task.usesService(lock)
            task.workspacePath.set(workspaceDir.absolutePath)
            task.localProperties.set(
                props.stringPropertyNames().associateWith(props::getProperty),
            )
            task.ambientPath.set(providers.environmentVariable("PATH").orElse(""))
            task.androidHome.set(
                providers.environmentVariable("ANDROID_HOME")
                    .orElse(providers.environmentVariable("ANDROID_SDK_ROOT")),
            )
            task.ndkVersion.set(providers.gradleProperty("ndkVersion"))
        }
    }
}

package buildlogic.bazel

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.OutputStream
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.Properties
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.Project
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.logging.Logger
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.Optional
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.kotlin.dsl.getByType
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

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val bazelExecutable: RegularFileProperty

    @get:Internal
    abstract val bazelSource: Property<String>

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
        val bazelFile = bazelExecutable.get().asFile
        if (!bazelFile.isFile || !bazelFile.canExecute()) {
            throw GradleException(
                "Resolved Bazel binary is not executable: ${bazelFile.absolutePath}",
            )
        }
        val bazel = bazelFile.absolutePath
        logger.lifecycle("Using Bazel {} [{}]", bazel, bazelSource.get())

        val sdk = resolveSdk()
        val ndk = sdk.resolve("ndk/${ndkVersion.get()}").canonicalFile
        if (!ndk.isDirectory) {
            throw GradleException("Missing Android NDK ${ndkVersion.get()}: $ndk")
        }

        val workspace = File(workspacePath.get())
        val targetList = targets.get()
        if (targetList.isEmpty()) {
            throw GradleException("BazelBundleTask requires at least one Bazel target")
        }

        // Materialize top-level bundle outputs locally even if .bazelrc.user enables
        // --remote_download_minimal for RBE builds/tests.
        val buildArgs = mutableListOf(
            bazel,
            "build",
            "--curses=no",
            "--color=no",
            "--remote_download_toplevel",
        )
        bazelConfig.orNull?.takeIf { it.isNotBlank() }?.let { buildArgs.add("--config=$it") }
        buildArgs.addAll(targetList)

        val env = buildMap {
            put("ANDROID_HOME", sdk.absolutePath)
            put("ANDROID_NDK_HOME", ndk.absolutePath)
            val path = buildBazelPath(ndk)
            if (path.isNotEmpty()) put("PATH", path)
        }

        // Bazel writes all INFO/progress lines to stderr; route normal output to Gradle lifecycle
        // so Android Studio only highlights actual ERROR/FATAL lines in red.
        BazelLogStream(logger).use { logStream ->
            execOps.exec {
                workingDir = workspace
                commandLine(buildArgs)
                environment(env)
                standardOutput = logStream
                errorOutput = logStream
            }
        }

        val cqueryOut = ByteArrayOutputStream()
        val cqueryErr = ByteArrayOutputStream()
        val cqueryArgs = mutableListOf(
            bazel,
            "cquery",
            "--curses=no",
            "--color=no",
            "--output=files",
        )
        bazelConfig.orNull?.takeIf { it.isNotBlank() }?.let { cqueryArgs.add("--config=$it") }
        cqueryArgs.add(targetList.joinToString(" + "))

        val cqueryResult = execOps.exec {
            workingDir = workspace
            commandLine(cqueryArgs)
            environment(env)
            standardOutput = cqueryOut
            errorOutput = cqueryErr
            isIgnoreExitValue = true
        }
        if (cqueryResult.exitValue != 0) {
            val stderrText = cqueryErr.toString(Charsets.UTF_8).trim()
            if (stderrText.isNotEmpty()) logger.error(stderrText)
            throw GradleException(
                "Bazel cquery failed with exit code ${cqueryResult.exitValue}",
            )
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
        return File(raw).canonicalFile
    }

    private fun buildBazelPath(ndk: File): String {
        val isWindows = File.separatorChar == '\\'
        val entries = mutableListOf<String>()
        // Expose NDK's bundled Python 3 to repository rules (deb_sysroot / submodules) so GUI IDE
        // builds do not depend on a system-installed python3.
        val prebuiltDir = ndk.resolve("toolchains/llvm/prebuilt")
            .listFiles()
            ?.firstOrNull { it.isDirectory }
        if (prebuiltDir != null) {
            val pythonDir = if (isWindows) {
                prebuiltDir.resolve("python3")
            } else {
                prebuiltDir.resolve("python3/bin")
            }
            if (pythonDir.isDirectory) {
                entries.add(pythonDir.absolutePath)
            }
        }
        entries.addAll(
            ambientPath.get()
                .split(File.pathSeparator)
                .map { it.trim() }
                .filter { it.isNotEmpty() },
        )
        if (!isWindows) {
            listOf("/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin")
                .filter { File(it).isDirectory }
                .forEach(entries::add)
        }
        return entries.distinct().joinToString(File.pathSeparator)
    }

    private fun copyIfChanged(src: File, dest: File) {
        dest.parentFile.mkdirs()
        if (
            dest.isFile &&
            dest.length() == src.length() &&
            PrepareBazelExecutable.sha256(dest) == PrepareBazelExecutable.sha256(src)
        ) {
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

    private class BazelLogStream(private val logger: Logger) : OutputStream() {
        private val lineBuf = ByteArrayOutputStream()

        @Synchronized
        override fun write(b: Int) {
            if (b == '\n'.code || b == '\r'.code) {
                emitLine()
            } else {
                lineBuf.write(b)
            }
        }

        @Synchronized
        override fun write(b: ByteArray, off: Int, len: Int) {
            var start = off
            val end = off + len
            for (i in off until end) {
                val ch = b[i].toInt()
                if (ch == '\n'.code || ch == '\r'.code) {
                    if (i > start) lineBuf.write(b, start, i - start)
                    emitLine()
                    start = i + 1
                }
            }
            if (end > start) {
                lineBuf.write(b, start, end - start)
            }
        }

        @Synchronized
        override fun close() {
            emitLine()
        }

        private fun emitLine() {
            if (lineBuf.size() == 0) return
            val line = lineBuf.toString(Charsets.UTF_8)
            lineBuf.reset()
            when {
                line.startsWith("ERROR:") ||
                    line.startsWith("FATAL:") ||
                    line.startsWith("FAILED:") -> logger.error(line)

                line.startsWith("WARNING:") -> logger.warn(line)

                else -> logger.lifecycle(line)
            }
        }
    }

    companion object {
        /** Wires Bazel toolchain, build lock, SDK/NDK discovery, and `local.properties`. */
        fun configure(task: BazelBundleTask, project: Project, workspaceDir: File) {
            val props = Properties()
            listOf(workspaceDir, project.rootDir)
                .distinct()
                .map { it.resolve("local.properties") }
                .filter { it.isFile }
                .forEach { file -> file.reader(Charsets.UTF_8).use { props.load(it) } }

            val toolchain = project.extensions.getByType<BazelToolchainExtension>()
            val providers = project.providers
            val lock = BazelBuildLock.register(project)
            task.bazelLock.set(lock)
            task.usesService(lock)
            task.bazelExecutable.set(toolchain.executable)
            task.bazelSource.set(toolchain.source)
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

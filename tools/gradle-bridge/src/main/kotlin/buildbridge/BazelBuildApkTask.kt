package buildbridge

import com.google.gson.GsonBuilder
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.RandomAccessFile
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction
import org.gradle.work.DisableCachingByDefault

/**
 * Delegates APK compilation and packaging entirely to Bazel and emits standard AGP
 * `output-metadata.json` so Android Studio installs, launches, and debugs the Bazel-built APK.
 */
@DisableCachingByDefault(because = "Delegates incremental compilation and remote caching to Bazel")
abstract class BazelBuildApkTask : DefaultTask() {
    init {
        outputs.upToDateWhen { false }
    }

    @get:Input
    abstract val bazelExecutable: Property<String>

    @get:Input
    abstract val workspaceDirPath: Property<String>

    @get:Input
    abstract val bazelTarget: Property<String>

    @get:Input
    abstract val applicationId: Property<String>

    @get:Input
    abstract val variantName: Property<String>

    @get:Input
    abstract val apkFileName: Property<String>

    @get:Input
    abstract val ndkVersion: Property<String>

    @get:Input
    abstract val minSdk: Property<Int>

    @get:Input
    abstract val redirectFilePath: Property<String>

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun buildApk() {
        val workspaceDir = File(workspaceDirPath.get())
        val bazel = bazelExecutable.get()
        val target = bazelTarget.get()
        val env = BazelBootstrap.buildEnv(workspaceDir, ndkVersion.get())
        val lockFile = File(workspaceDir, ".ide/bazel-build.lock").apply { parentFile.mkdirs() }

        val builtApk = RandomAccessFile(lockFile, "rw").use { raf ->
            raf.channel.lock().use {
                invokeBazelBuild(workspaceDir, env, bazel, target)
            }
        }

        val outDirFile = outputDir.get().asFile
        if (outDirFile.exists()) {
            outDirFile.listFiles()?.forEach { it.deleteRecursively() }
        }
        outDirFile.mkdirs()

        val destApk = File(outDirFile, apkFileName.get())
        Files.copy(builtApk, destApk.toPath(), StandardCopyOption.REPLACE_EXISTING)
        val metadataFile = writeOutputMetadata(outDirFile, destApk.name)
        writeListingRedirect(metadataFile, File(redirectFilePath.get()))

        logger.lifecycle("Materialized Bazel APK ($target) -> ${destApk.absolutePath}")
    }

    private fun writeOutputMetadata(outDirFile: File, fileName: String): File {
        val metadata = linkedMapOf(
            "version" to 3,
            "artifactType" to linkedMapOf("type" to "APK", "kind" to "Directory"),
            "applicationId" to applicationId.get(),
            "variantName" to variantName.get(),
            "elements" to listOf(
                linkedMapOf(
                    "type" to "SINGLE",
                    "filters" to emptyList<Any>(),
                    "attributes" to emptyList<Any>(),
                    "versionCode" to 1,
                    "versionName" to "1.0",
                    "outputFile" to fileName,
                ),
            ),
            "elementType" to "File",
            "minSdkVersionForDexing" to minSdk.get(),
        )
        val json = GsonBuilder().setPrettyPrinting().create().toJson(metadata) + "\n"
        val metadataFile = File(outDirFile, "output-metadata.json")
        metadataFile.writeText(json, Charsets.UTF_8)
        return metadataFile
    }

    private fun writeListingRedirect(metadataFile: File, redirectFile: File) {
        if (redirectFile.path.isBlank()) return
        redirectFile.parentFile?.mkdirs()
        val rel = runCatching {
            redirectFile.parentFile.toPath().relativize(metadataFile.toPath()).toString()
        }.getOrElse { metadataFile.canonicalPath }.replace('\\', '/')
        redirectFile.writeText(
            "#- File Locator -\nlistingFile=$rel\n",
            Charsets.UTF_8,
        )
    }

    private fun invokeBazelBuild(
        workspaceDir: File,
        env: Map<String, String>,
        bazel: String,
        target: String,
    ): Path {
        val execRoot = Path.of(
            captureStdout(workspaceDir, env, listOf(bazel, "info", "execution_root")).trim(),
        )
        val bepFile = Files.createTempFile("bazel-apk-bep-", ".json")
        try {
            val cmd = listOf(
                bazel,
                "build",
                "--remote_download_toplevel",
                "--build_event_json_file=$bepFile",
                target,
            )
            logger.lifecycle("Building APK via Bazel: ${cmd.joinToString(" ")}")
            val proc = ProcessBuilder(cmd)
                .directory(workspaceDir)
                .apply { environment().putAll(env) }
                .inheritIO()
                .start()
            val rc = proc.waitFor()
            if (rc != 0) {
                throw GradleException("Bazel APK build failed for $target (exit code $rc)")
            }
            val expectedName = target.substringAfter(':') + ".apk"
            val apks = BazelIdeSync.parseBepFiles(bepFile, execRoot, ".apk")
            return apks.firstOrNull { it.fileName.toString() == expectedName }
                ?: apks.lastOrNull()
                ?: throw GradleException("Bazel build succeeded for $target but emitted no .apk")
        } finally {
            Files.deleteIfExists(bepFile)
        }
    }

    private fun captureStdout(dir: File, env: Map<String, String>, cmd: List<String>): String {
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
            throw GradleException("Command failed ($rc): ${err.toString(Charsets.UTF_8)}")
        }
        return out.toString(Charsets.UTF_8)
    }
}

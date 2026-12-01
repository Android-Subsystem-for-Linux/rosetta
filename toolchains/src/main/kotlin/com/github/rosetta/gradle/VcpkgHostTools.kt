package com.github.rosetta.gradle

import java.io.File
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputDirectory
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Installs vcpkg ports for the host triplet into a dedicated install root.
 *
 * The Cosmopolitan triplets cross-compile, so their tools are target ELFs. Host-side tools such as
 * `qjsc` have to be built natively, otherwise the build machine cannot run them.
 */
abstract class VcpkgHostTools : DefaultTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val vcpkgStamp: ConfigurableFileCollection

    @get:Input
    abstract val triplet: Property<String>

    @get:Input
    abstract val ports: ListProperty<String>

    @get:Input
    abstract val binaryCache: Property<String>

    @get:OutputDirectory
    abstract val installRoot: DirectoryProperty

    @get:Inject
    abstract val execOperations: ExecOperations

    @TaskAction
    fun install() {
        val root = PrepareVcpkg.resolveRootFromStamp(vcpkgStamp.files.first())
        val cache = File(binaryCache.get())
        val downloads = File(cache, "downloads")
        downloads.mkdirs()
        cache.mkdirs()
        val vcpkg = File(
            root,
            if (System.getProperty("os.name").lowercase().contains("windows")) {
                "vcpkg.exe"
            } else {
                "vcpkg"
            },
        )
        execOperations.exec {
            // 在仓库外的空目录执行：vcpkg 会向上找 vcpkg.json，模块目录里的 manifest 会被误用。
            val workDir = File(System.getProperty("java.io.tmpdir"), "rosetta-vcpkg-host")
            workDir.mkdirs()
            workingDir = workDir
            environment("VCPKG_DISABLE_METRICS", "1")
            environment("VCPKG_DOWNLOADS", downloads.absolutePath)
            environment("VCPKG_DEFAULT_BINARY_CACHE", cache.absolutePath)
            commandLine(
                buildList {
                    add(vcpkg.absolutePath)
                    add("install")
                    addAll(ports.get())
                    add("--triplet")
                    add(triplet.get())
                    add("--x-install-root=${installRoot.get().asFile.absolutePath}")
                    add("--x-buildtrees-root=${temporaryDir.resolve("buildtrees").absolutePath}")
                    add("--x-packages-root=${temporaryDir.resolve("packages").absolutePath}")
                    add("--no-print-usage")
                },
            )
        }
        val qjsc = installRoot.get().asFile.resolve("${triplet.get()}/tools/quickjs-ng/qjsc")
        if (!qjsc.isFile) {
            throw GradleException("vcpkg 没有安装 qjsc：$qjsc")
        }
    }
}

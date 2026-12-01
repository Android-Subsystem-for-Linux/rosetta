package com.github.rosetta.gradle

import java.io.File
import java.util.Locale
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.OutputFile
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Fuses an x86_64 and an aarch64 Cosmopolitan ELF into a single Fat APE executable via `apelink`.
 */
abstract class ApeLink : DefaultTask() {
    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val cosmoccStamp: RegularFileProperty

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val x64Binary: RegularFileProperty

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val arm64Binary: RegularFileProperty

    @get:OutputFile
    abstract val outputBinary: RegularFileProperty

    @get:Inject
    abstract val execOperations: ExecOperations

    @TaskAction
    fun link() {
        val root = PrepareCosmocc.resolveRootFromStamp(cosmoccStamp.get().asFile)
        val apelink = requireExecutable(root, "bin/apelink")
        val pecheck = requireExecutable(root, "bin/pecheck")
        val loaderX64 = requireFile(root, "bin/ape-x86_64.elf")
        val loaderA64 = requireFile(root, "bin/ape-aarch64.elf")
        val loaderM1 = requireFile(root, "bin/ape-m1.c")
        val output = outputBinary.get().asFile
        output.parentFile.mkdirs()
        output.delete()
        val isWindows = System.getProperty("os.name").lowercase(Locale.ROOT).contains("windows")
        fun apeArgs(binary: File, vararg extra: String): List<String> = if (isWindows) {
            listOf(binary.absolutePath) + extra
        } else {
            listOf("/bin/sh", binary.absolutePath) + extra
        }
        execOperations.exec {
            environment("SOURCE_DATE_EPOCH", "0")
            commandLine(
                apeArgs(
                    apelink,
                    "-l",
                    loaderX64.absolutePath,
                    "-l",
                    loaderA64.absolutePath,
                    "-M",
                    loaderM1.absolutePath,
                    "-o",
                    output.absolutePath,
                    x64Binary.get().asFile.absolutePath,
                    arm64Binary.get().asFile.absolutePath,
                ),
            )
        }
        execOperations.exec {
            commandLine(apeArgs(pecheck, output.absolutePath))
        }
        if (!output.isFile || output.length() == 0L) {
            throw GradleException("apelink 未产出有效的 Fat APE：$output")
        }
        output.setExecutable(true, false)
    }

    private fun requireExecutable(root: File, relative: String): File =
        requireFile(root, relative).also {
            if (!it.canExecute()) throw GradleException("cosmocc 工具不可执行：$it")
        }

    private fun requireFile(root: File, relative: String): File = File(root, relative).also {
        if (!it.isFile) throw GradleException("cosmocc 缺少 $relative：$it")
    }
}

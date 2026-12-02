package com.github.rosetta.gradle

import java.io.File
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputFile

/**
 * Binds Go packages into one Android AAR with gomobile. A process has a single Go runtime, so
 * every exported package of a variant goes into one binding. The task always runs and leaves
 * dependency checks to the Go build cache.
 */
abstract class GomobileBind : ToolExec() {
    @get:Internal
    abstract val gomobile: Property<String>

    /** gomobile 的完整命令行，任务执行时才求值，配置期不读取任何子模块。 */
    @get:Internal
    abstract val command: ListProperty<String>

    @get:OutputFile
    abstract val aarFile: RegularFileProperty

    @get:OutputFile
    abstract val sourcesJar: RegularFileProperty

    init {
        outputs.upToDateWhen { false }
    }

    override fun toolDirectories(toolchain: Toolchain): List<String> =
        listOf(File(toolchain.go).parent)

    override fun prepare(toolchain: Toolchain) {
        executable = gomobile.get()
        environment.remove("GOROOT")
        environment("ANDROID_NDK_HOME", toolchain.ndk.absolutePath)
        // gomobile 生成 Android 绑定时沿用调用环境的 GOARCH。
        environment("GOARCH", "arm64")
        environment("CGO_ENABLED", "1")
        args(command.get())
    }
}

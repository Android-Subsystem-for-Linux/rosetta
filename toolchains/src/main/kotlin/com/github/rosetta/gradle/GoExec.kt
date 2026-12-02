package com.github.rosetta.gradle

import java.io.File
import org.gradle.api.GradleException
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.options.Option

/** Runs a Go program with the configured arguments followed by the words of `--args`. */
abstract class GoExec : ToolExec() {
    /** A program of the Go distribution, `go` or `gofmt`. */
    @get:Input
    abstract val program: Property<String>

    /** Builds for the product target: android/arm64 with cgo through the NDK clang. */
    @get:Input
    abstract val android: Property<Boolean>

    @get:Input
    @get:Option(option = "args", description = "Arguments appended to the command line.")
    abstract val commandArguments: Property<String>

    init {
        program.convention("go")
        android.convention(false)
        commandArguments.convention("")
    }

    override fun toolDirectories(toolchain: Toolchain): List<String> =
        listOf(File(toolchain.go).parent)

    override fun prepare(toolchain: Toolchain) {
        val raw = program.get()
        val name = if (File.separatorChar == '\\' && !raw.endsWith(".exe")) "$raw.exe" else raw
        executable = File(toolchain.go).resolveSibling(name).path
        // Let the resolved Go binary discover its own GOROOT instead of inheriting a host one.
        environment.remove("GOROOT")
        if (android.get()) {
            environment(
                mapOf(
                    "GOOS" to "android",
                    "GOARCH" to "arm64",
                    "CGO_ENABLED" to "1",
                    "CC" to toolchain.androidClang.absolutePath,
                ),
            )
        }
        args(split(commandArguments.get()))
    }

    /** Splits like a shell: whitespace separates words, single or double quotes group them. */
    private fun split(line: String): List<String> {
        val words = mutableListOf<String>()
        val word = StringBuilder()
        var quote: Char? = null
        var started = false
        for (c in line) {
            when {
                quote != null && c == quote -> quote = null

                quote != null -> word.append(c)

                c == '\'' || c == '"' -> {
                    quote = c
                    started = true
                }

                c.isWhitespace() -> {
                    if (started) words += word.toString()
                    word.clear()
                    started = false
                }

                else -> {
                    word.append(c)
                    started = true
                }
            }
        }
        if (quote != null) throw GradleException("--args 有未闭合的引号：$line")
        if (started) words += word.toString()
        return words
    }
}

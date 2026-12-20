package buildtools.gobind.codegen

import buildtools.common.ArgParser
import buildtools.gobind.codegen.KotlinEmitterHelpers.EmittedOutput
import buildtools.gobind.codegen.KotlinEmitterHelpers.writeDeterministicSrcjar
import buildtools.gobind.codegen.KotlinEmitterHelpers.writeTextFile
import buildtools.gobind.ir.Module
import java.nio.file.Files

/** CLI entry point for generating `gobind` shared Kotlin runtime or IR-driven JNA bindings. */
object GobindCodegenMain {
    @JvmStatic
    fun main(args: Array<String>) {
        val parser = ArgParser.parse(args, switches = setOf("--runtime-only", "--dump-text"))
        val runtimeOnly = parser.hasSwitch("--runtime-only")
        val dumpText = parser.hasSwitch("--dump-text")
        val srcjar = parser.requirePath("--srcjar")
        val proguard = parser.requirePath("--proguard")

        val output: EmittedOutput = if (runtimeOnly) {
            val runtimePkg = parser.string("--runtime-pkg", "")
            require(runtimePkg.isNotBlank()) { "Missing --runtime-pkg" }
            val cleanerClass = parser.string("--cleaner-class", "").ifBlank { null }
            parser.requireAllConsumed()
            RuntimeEmitter.emit(runtimePackage = runtimePkg, cleanerClass = cleanerClass)
        } else {
            val irPath = parser.requirePath("--ir")
            parser.requireAllConsumed()
            val module = Files.newInputStream(irPath).use(Module::parseFrom)
            KotlinPoetEmitter.emit(module)
        }

        writeDeterministicSrcjar(output.files, srcjar)
        writeTextFile(output.proguard, proguard)

        if (dumpText) {
            for ((entryPath, content) in output.files) {
                println("=== $entryPath ===")
                println(content)
            }
            println("=== consumer.pro ===")
            println(output.proguard)
        }
    }
}

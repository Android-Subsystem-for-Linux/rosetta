package buildtools.gobind.codegen

import buildtools.common.ArgParser
import buildtools.gobind.codegen.KotlinEmitterHelpers.writeDeterministicSrcjar
import buildtools.gobind.codegen.KotlinEmitterHelpers.writeTextFile
import buildtools.gobind.ir.Module
import java.nio.file.Files

/** CLI entry point for generating IR-driven pure-Kotlin JNA `gobind` bindings. */
object GobindCodegenMain {
    @JvmStatic
    fun main(args: Array<String>) {
        val parser = ArgParser.parse(args, switches = setOf("--dump-text"))
        val dumpText = parser.hasSwitch("--dump-text")
        val irPath = parser.requirePath("--ir")
        val srcjar = parser.requirePath("--srcjar")
        val proguard = parser.requirePath("--proguard")
        parser.requireAllConsumed()

        val module = Files.newInputStream(irPath).use(Module::parseFrom)
        val output = KotlinPoetEmitter.emit(module)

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

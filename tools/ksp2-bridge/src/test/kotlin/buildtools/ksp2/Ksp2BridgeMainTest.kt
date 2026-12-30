package buildtools.ksp2

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.PrintStream
import java.nio.charset.StandardCharsets
import java.nio.file.Path
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class Ksp2BridgeMainTest {
    @Test
    fun resolveZipEntryTargetAllowsNestedPathsAndRejectsTraversal() {
        val root = Path.of("build/ksp2/sj0").toAbsolutePath().normalize()
        assertEquals(
            root.resolve("pkg/Generated.kt"),
            Ksp2BridgeMain.resolveZipEntryTarget(root, "pkg/Generated.kt"),
        )
        for (bad in listOf("../escape.kt", "pkg/../../escape.kt", "/tmp/abs.kt")) {
            val err = runCatching {
                Ksp2BridgeMain.resolveZipEntryTarget(root, bad)
            }.exceptionOrNull()
            assertTrue("Expected rejection for $bad, got $err", err is IllegalArgumentException)
        }
    }

    @Test
    fun persistentWorkerPropagatesVirtualMachineErrorAndHandlesNormalFailures() {
        val okAndFailInput =
            """{"requestId":1,"arguments":[]}""" + "\n" +
                """{"requestId":2,"arguments":[]}""" + "\n"
        val outBytes = ByteArrayOutputStream()
        var calls = 0
        Ksp2BridgeMain.runWorkerLoop(
            ByteArrayInputStream(okAndFailInput.toByteArray(StandardCharsets.UTF_8)),
            PrintStream(outBytes, true, StandardCharsets.UTF_8),
        ) {
            calls++
            if (calls == 1) throw IllegalStateException("recoverable failure")
        }
        val lines = outBytes.toString(StandardCharsets.UTF_8).lines().filter { it.isNotBlank() }
        assertEquals(2, lines.size)
        assertTrue(lines[0].contains(""""exitCode":1"""))
        assertTrue(lines[1].contains(""""exitCode":0"""))

        val oomInput = """{"requestId":3,"arguments":[]}""" + "\n"
        val oomOut = ByteArrayOutputStream()
        var caught: VirtualMachineError? = null
        try {
            Ksp2BridgeMain.runWorkerLoop(
                ByteArrayInputStream(oomInput.toByteArray(StandardCharsets.UTF_8)),
                PrintStream(oomOut, true, StandardCharsets.UTF_8),
            ) {
                throw OutOfMemoryError("simulated OOM")
            }
        } catch (e: VirtualMachineError) {
            caught = e
        }
        assertTrue(
            "Expected VirtualMachineError to propagate, got $caught",
            caught is OutOfMemoryError,
        )
        assertTrue("Worker must not emit a normal response on OOM", oomOut.size() == 0)
    }
}

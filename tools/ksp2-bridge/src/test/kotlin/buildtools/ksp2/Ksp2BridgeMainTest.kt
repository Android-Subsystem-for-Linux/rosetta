package buildtools.ksp2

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
}

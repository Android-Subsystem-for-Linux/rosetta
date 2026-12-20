package buildtools.gobind.tests

import buildtools.gobind.testrt.GoRuntime
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

/** Verifies GoRuntime rejects usage before any native library is loaded (isolated JVM process). */
class GoRuntimeUnloadedTest {
    @Test
    fun unloadedGuardThrowsIllegalState() {
        assertNull(GoRuntime.loadedLibraryName())
        assertThrows(IllegalStateException::class.java) {
            GoRuntime.requireLoaded()
        }
    }
}

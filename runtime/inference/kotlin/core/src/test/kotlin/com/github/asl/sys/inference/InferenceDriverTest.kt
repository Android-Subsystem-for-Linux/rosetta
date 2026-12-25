package com.github.asl.sys.inference

import com.github.asl.container.DriverPlan
import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

class InferenceDriverTest {
    @Test
    fun plansSharedSingletonForRootContainerAndRejectsSubcontainer() {
        val driver = InferenceDriver()
        assertNull(driver.plan("cid-1", emptyMap(), isSubcontainer = false))
        assertNull(
            driver.plan("cid-1", mapOf("dev.asl.inference" to "false"), isSubcontainer = false),
        )

        val plan = driver.plan(
            "cid-1",
            mapOf("dev.asl.inference" to "true"),
            isSubcontainer = false,
        )
        assertEquals(DriverPlan.SharedSingleton(InferenceService.TYPE), plan)

        assertThrows(IllegalArgumentException::class.java) {
            driver.plan("cid-2", mapOf("dev.asl.inference" to "true"), isSubcontainer = true)
        }
    }

    @Test
    fun derivesDeterministicHex16PathsAndScansActiveSocketDirs() {
        val tmp = Files.createTempDirectory("asl-inference-paths").toFile()
        try {
            val key = InferencePaths.containerKey("container-alpha")
            assertEquals(16, key.length)
            assertEquals(key, InferencePaths.containerKey("container-alpha"))
            assertEquals(
                File(tmp, "run/inference/$key/s/grpc.sock"),
                InferencePaths.grpcSocketFileForKey(tmp, key),
            )
            assertEquals(
                File(tmp, "run/inference/$key/dbus.sock"),
                InferencePaths.dbusSocketFileForKey(tmp, key),
            )
            assertEquals(
                File(tmp, "run/inference/models/$key"),
                InferencePaths.modelsDirectory(tmp, "container-alpha"),
            )

            File(tmp, "run/inference/$key/s").mkdirs()
            File(tmp, "run/inference/models/$key").mkdirs()
            File(tmp, "run/inference/not-a-hex-dir/s").mkdirs()

            assertEquals(listOf(key), InferencePaths.scanActiveContainerKeys(tmp))
        } finally {
            tmp.deleteRecursively()
        }
    }
}

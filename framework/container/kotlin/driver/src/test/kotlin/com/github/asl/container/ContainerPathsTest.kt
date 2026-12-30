package com.github.asl.container

import com.github.asl.foundation.io.HexIds
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class ContainerPathsTest {
    @Test
    fun derivesDeterministicShortHashSocketDirMatchingGoMountspec() {
        val dataDir = File("/data/user/0/app")
        val containerId = "moby:abcdef0123456789"
        val expectedKey = HexIds.sha256Hex16(containerId)

        assertEquals(expectedKey, ContainerPaths.containerKey(containerId))
        assertEquals(
            File("/data/user/0/app/run/tpm/$expectedKey"),
            ContainerPaths.containerSocketDirectory(dataDir, "tpm", containerId),
        )
        assertEquals(
            File("/data/user/0/app/run/inference/$expectedKey"),
            ContainerPaths.containerSocketDirectoryForKey(dataDir, "inference", expectedKey),
        )
    }

    @Test
    fun rejectsEmptyContainerId() {
        assertThrows(IllegalArgumentException::class.java) {
            ContainerPaths.containerKey("")
        }
    }

    @Test
    fun annotationKeysCarryCanonicalPrefix() {
        val keys = listOf(
            ContainerAnnotations.AUDIO,
            ContainerAnnotations.BLUETOOTH,
            ContainerAnnotations.CA_CERTS,
            ContainerAnnotations.CAMERA,
            ContainerAnnotations.CODEC,
            ContainerAnnotations.GRAPHICS,
            ContainerAnnotations.GRAPHICS_VULKAN_DRIVER,
            ContainerAnnotations.INFERENCE,
            ContainerAnnotations.TPM,
            ContainerAnnotations.TPM_NAME,
            ContainerAnnotations.USB,
        )
        assertEquals(keys.size, keys.toSet().size)
        for (key in keys) {
            assertTrue(key.startsWith(ContainerAnnotations.PREFIX))
        }
    }
}

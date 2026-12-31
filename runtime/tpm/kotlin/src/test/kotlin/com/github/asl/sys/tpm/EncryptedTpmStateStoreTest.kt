package com.github.asl.sys.tpm

import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class EncryptedTpmStateStoreTest {
    @Test
    fun pathsSeparateAnonymousAndNamedInstances() {
        val root = File("/tmp/asl-data")
        val anon = TpmPaths.persistentTarget(root, TpmArguments("moby:abc"))
        val named = TpmPaths.persistentTarget(root, TpmArguments("moby:abc", stateName = "my-tpm"))
        assertTrue(anon.keyAlias.startsWith("asl.tpm.c."))
        assertTrue(named.keyAlias.startsWith("asl.tpm.n."))
        assertNotEquals(anon.stateDir, named.stateDir)
        assertEquals(
            TpmPaths.persistentTarget(root, TpmArguments("moby:xyz", stateName = "my-tpm")),
            named,
        )
        assertThrows(IllegalArgumentException::class.java) {
            TpmPaths.containerPersistentTarget(root, "")
        }
    }

    @Test
    fun deleteAtomicRemovesBaseBackupAndTempFiles() {
        val root = Files.createTempDirectory("asl-tpm-atomic-del").toFile()
        try {
            val baseFile = File(root, "permall.bin")
            val bakFile = File(root, "permall.bin.bak")
            val newFile = File(root, "permall.bin.new")
            assertFalse(EncryptedTpmStateStore.deleteAtomic(baseFile))

            baseFile.writeBytes("state".toByteArray(Charsets.UTF_8))
            bakFile.writeBytes("legacy-backup".toByteArray(Charsets.UTF_8))
            newFile.writeBytes("partial-write".toByteArray(Charsets.UTF_8))
            assertTrue(EncryptedTpmStateStore.deleteAtomic(baseFile))
            assertFalse("base file must be removed", baseFile.exists())
            assertFalse(".bak file must be removed", bakFile.exists())
            assertFalse(".new file must be removed", newFile.exists())

            // Deleting when only a stale .bak file remains still cleans it up.
            bakFile.writeBytes("orphaned-backup".toByteArray(Charsets.UTF_8))
            assertTrue(EncryptedTpmStateStore.deleteAtomic(baseFile))
            assertFalse("orphaned .bak file must be removed", bakFile.exists())
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun containerCleanerRemovesOnlyAnonymousStateAndSocketDirs() {
        val root = Files.createTempDirectory("asl-tpm-cleaner").toFile()
        try {
            val cid = "moby:container-clean"
            val otherCid = "moby:container-keep"

            val target = TpmPaths.containerPersistentTarget(root, cid)
            val socketDir = TpmPaths.socketDirectory(root, cid)
            val named = TpmPaths.persistentTarget(root, TpmArguments(cid, stateName = "named-tpm"))
            val otherTarget = TpmPaths.containerPersistentTarget(root, otherCid)
            val otherSocketDir = TpmPaths.socketDirectory(root, otherCid)

            listOf(target.stateDir, socketDir, named.stateDir, otherTarget.stateDir, otherSocketDir)
                .forEach { dir ->
                    dir.mkdirs()
                    File(dir, "marker").writeText("x")
                }

            assertEquals(target, TpmDriver.deleteContainerDirectories(root, cid))
            assertNull(TpmDriver.deleteContainerDirectories(root, cid))
            assertNull(TpmDriver.deleteContainerDirectories(root, ""))

            assertFalse("anonymous state dir must be removed", target.stateDir.exists())
            assertFalse("run/tpm/<hex16> socket dir must be removed", socketDir.exists())
            assertTrue("named TPM state dir must remain intact", named.stateDir.exists())
            assertTrue(
                "other container state dir must remain intact",
                otherTarget.stateDir.exists(),
            )
            assertTrue(
                "other container socket dir must remain intact",
                otherSocketDir.exists(),
            )
        } finally {
            root.deleteRecursively()
        }
    }
}

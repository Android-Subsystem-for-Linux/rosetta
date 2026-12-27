package com.github.asl.sys.tpm

import com.github.asl.foundation.os.KeyStoreEnvelope
import com.github.asl.sys.tpm.bindings.TpmException
import java.io.File
import java.nio.file.Files
import java.security.SecureRandom
import javax.crypto.SecretKey
import javax.crypto.spec.SecretKeySpec
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class EncryptedTpmStateStoreTest {
    private class InMemoryKeyProvider : KeyStoreEnvelope.KeyProvider {
        private val random = SecureRandom()
        private val keys = LinkedHashMap<String, SecretKey>()

        override fun getOrCreateKey(alias: String): SecretKey = keys.getOrPut(alias) {
            SecretKeySpec(ByteArray(32).also(random::nextBytes), "AES")
        }

        override fun getExistingKey(alias: String): SecretKey? = keys[alias]

        override fun deleteKey(alias: String) {
            keys.remove(alias)
        }
    }

    private fun testStore(
        root: File,
        args: TpmArguments,
        envelope: KeyStoreEnvelope,
    ): EncryptedTpmStateStore = EncryptedTpmStateStore(
        target = TpmPaths.persistentTarget(root, args),
        envelope = envelope,
        readUnsealed = { file, alias, aad ->
            if (file.isFile) envelope.unseal(alias, file.readBytes(), aad) else null
        },
        writeSealed = { file, alias, data, aad ->
            val sealed = envelope.seal(alias, data, aad)
            file.parentFile?.mkdirs()
            file.writeBytes(sealed)
        },
    )

    @Test
    fun encryptsRuntimeBlobsAndIsolatesContainers() {
        val root = Files.createTempDirectory("asl-tpm-store").toFile()
        try {
            val envelope = KeyStoreEnvelope(InMemoryKeyProvider())
            val storeA = testStore(root, TpmArguments("moby:container-a"), envelope)
            val storeB = testStore(root, TpmArguments("moby:container-b"), envelope)
            storeA.prepareKeys()
            storeB.prepareKeys()

            assertNull(storeA.load("permall"))
            val payload = "secret-tpm-seed-and-nv".toByteArray(Charsets.UTF_8)
            storeA.store("permall", payload)

            val rawOnDisk = File(
                TpmPaths.persistentTarget(root, TpmArguments("moby:container-a")).stateDir,
                "permall.bin",
            ).readBytes()
            assertFalse("On-disk blob must not contain plaintext", rawOnDisk.contentEquals(payload))
            assertArrayEquals(payload, storeA.load("permall"))
            assertNull(storeB.load("permall"))

            // Copying container A's ciphertext into container B must fail AAD/key verification.
            val fileB = File(
                TpmPaths.persistentTarget(root, TpmArguments("moby:container-b")).stateDir,
                "permall.bin",
            )
            fileB.parentFile?.mkdirs()
            fileB.writeBytes(rawOnDisk)
            assertThrows(TpmException::class.java) { storeB.load("permall") }

            storeA.delete("permall", mustExist = true)
            assertNull(storeA.load("permall"))
            assertThrows(TpmException::class.java) { storeA.delete("permall", mustExist = true) }
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun checkpointSealTransfersAcrossContainersOnSameDevice() {
        val root = Files.createTempDirectory("asl-tpm-snap").toFile()
        try {
            val sharedDeviceKeys = KeyStoreEnvelope(InMemoryKeyProvider())
            val source = testStore(root, TpmArguments("moby:src"), sharedDeviceKeys)
            val target = testStore(root, TpmArguments("moby:dst"), sharedDeviceKeys)
            source.prepareKeys()
            target.prepareKeys()

            val snapPlaintext = "TSNP-perm-and-volatile-state".toByteArray(Charsets.UTF_8)
            val sealed = source.sealCheckpoint(snapPlaintext)
            assertFalse(sealed.contentEquals(snapPlaintext))

            // Different container on the SAME device unseals via global checkpoint key.
            assertArrayEquals(snapPlaintext, target.unsealCheckpoint(sealed))

            // Another device without the checkpoint key cannot unseal.
            val otherDevice = testStore(
                root,
                TpmArguments("moby:other"),
                KeyStoreEnvelope(InMemoryKeyProvider()),
            )
            assertThrows(TpmException::class.java) { otherDevice.unsealCheckpoint(sealed) }
        } finally {
            root.deleteRecursively()
        }
    }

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
    }

    @Test
    fun deleteRemovesAtomicBackupAndTempFiles() {
        val root = Files.createTempDirectory("asl-tpm-atomic-del").toFile()
        try {
            val envelope = KeyStoreEnvelope(InMemoryKeyProvider())
            val args = TpmArguments("moby:atomic-del")
            val store = testStore(root, args, envelope)
            store.prepareKeys()
            store.store("permall", "state".toByteArray(Charsets.UTF_8))

            val stateDir = TpmPaths.persistentTarget(root, args).stateDir
            val baseFile = File(stateDir, "permall.bin")
            val bakFile = File(stateDir, "permall.bin.bak")
            val newFile = File(stateDir, "permall.bin.new")
            bakFile.writeBytes("legacy-backup".toByteArray(Charsets.UTF_8))
            newFile.writeBytes("partial-write".toByteArray(Charsets.UTF_8))
            assertTrue(baseFile.exists() && bakFile.exists() && newFile.exists())

            store.delete("permall", mustExist = true)
            assertFalse("base file must be removed", baseFile.exists())
            assertFalse(".bak file must be removed by AtomicFile.delete()", bakFile.exists())
            assertFalse(".new file must be removed by AtomicFile.delete()", newFile.exists())

            // Deleting when only a stale .bak file remains still cleans it up.
            bakFile.writeBytes("orphaned-backup".toByteArray(Charsets.UTF_8))
            store.delete("permall", mustExist = true)
            assertFalse("orphaned .bak file must be removed", bakFile.exists())
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun containerCleanerRemovesPersistentStateSocketDirAndKeyAlias() {
        val root = Files.createTempDirectory("asl-tpm-cleaner").toFile()
        try {
            val keyProvider = InMemoryKeyProvider()
            val envelope = KeyStoreEnvelope(keyProvider)
            val cleaner = TpmDriver(envelope)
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
            envelope.ensureKey(target.keyAlias)
            envelope.ensureKey(named.keyAlias)
            envelope.ensureKey(otherTarget.keyAlias)

            cleaner.deleteContainerState(root, cid)

            assertFalse("anonymous state dir must be removed", target.stateDir.exists())
            assertFalse("run/tpm/<hex16> socket dir must be removed", socketDir.exists())
            assertNull(
                "container key alias must be deleted",
                keyProvider.getExistingKey(target.keyAlias),
            )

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

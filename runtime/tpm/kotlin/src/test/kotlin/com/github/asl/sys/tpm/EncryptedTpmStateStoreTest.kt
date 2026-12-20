package com.github.asl.sys.tpm

import com.github.asl.foundation.KeyStoreEnvelope
import com.github.asl.parcel.tpm.TpmArguments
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
        readFile = { file -> if (file.isFile) file.readBytes() else null },
        writeFile = { file, bytes ->
            file.parentFile?.mkdirs()
            file.writeBytes(bytes)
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
}

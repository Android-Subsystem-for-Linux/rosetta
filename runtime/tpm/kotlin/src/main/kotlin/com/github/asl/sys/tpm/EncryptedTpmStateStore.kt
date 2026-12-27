package com.github.asl.sys.tpm

import androidx.core.util.AtomicFile
import com.github.asl.foundation.os.KeyStoreEnvelope
import com.github.asl.sys.tpm.bindings.TpmException
import com.github.asl.sys.tpm.bindings.TpmStateStore
import java.io.File
import java.io.FileNotFoundException

/**
 * AndroidKeyStore-backed NVRAM and checkpoint snapshot store implementing UniFFI [TpmStateStore].
 *
 * Runtime blobs (`permall`, etc.) are sealed under the target's per-instance AES-256-GCM key and
 * stored atomically at `0600` inside a `0700` parent directory via [KeyStoreEnvelope.sealToFile].
 * Hot checkpoint snapshots are sealed and unsealed under [TpmPaths.CHECKPOINT_KEY_ALIAS].
 */
internal class EncryptedTpmStateStore(
    private val target: TpmPaths.PersistentTarget,
    private val envelope: KeyStoreEnvelope = KeyStoreEnvelope(),
    private val readUnsealed: (File, String, ByteArray) -> ByteArray? = envelope::unsealFileOrNull,
    private val writeSealed: (File, String, ByteArray, ByteArray) -> Unit =
        { file, alias, data, aad ->
            envelope.sealToFile(file, alias, data, aad, privateParent = true)
        },
) : TpmStateStore {
    fun prepareKeys() {
        envelope.ensureKey(target.keyAlias)
        envelope.ensureKey(TpmPaths.CHECKPOINT_KEY_ALIAS)
    }

    override fun load(name: String): ByteArray? = wrapError("load($name)") {
        readUnsealed(blobFile(name), target.keyAlias, blobAad(name))
    }

    override fun store(name: String, data: ByteArray) = wrapError("store($name)") {
        writeSealed(blobFile(name), target.keyAlias, data, blobAad(name))
    }

    override fun delete(name: String, mustExist: Boolean) = wrapError("delete($name)") {
        val file = blobFile(name)
        val deleted = deleteAtomic(file)
        if (mustExist && !deleted) {
            throw FileNotFoundException("TPM NVRAM blob not found: ${file.name}")
        }
    }

    override fun sealCheckpoint(plaintext: ByteArray): ByteArray = wrapError("sealCheckpoint") {
        envelope.seal(TpmPaths.CHECKPOINT_KEY_ALIAS, plaintext, TpmPaths.CHECKPOINT_AAD)
    }

    override fun unsealCheckpoint(ciphertext: ByteArray): ByteArray =
        wrapError("unsealCheckpoint") {
            envelope.unseal(TpmPaths.CHECKPOINT_KEY_ALIAS, ciphertext, TpmPaths.CHECKPOINT_AAD)
        }

    private fun blobFile(name: String): File {
        require(TpmArguments.isValidStateName(name)) { "Invalid TPM NVRAM blob name: '$name'" }
        return File(target.stateDir, "$name.bin")
    }

    private fun blobAad(name: String): ByteArray =
        "${target.aadPrefix}:$name".toByteArray(Charsets.UTF_8)

    private inline fun <T> wrapError(op: String, block: () -> T): T = try {
        block()
    } catch (error: TpmException) {
        throw error
    } catch (error: Throwable) {
        throw TpmException.Message("$op failed: ${error.message ?: error.javaClass.simpleName}")
            .apply { initCause(error) }
    }

    companion object {
        private fun deleteAtomic(file: File): Boolean {
            val backupFile = File("${file.path}.bak")
            val newFile = File("${file.path}.new")
            val existed = file.exists() || backupFile.exists() || newFile.exists()
            AtomicFile(file).delete()
            return existed && !file.exists() && !backupFile.exists() && !newFile.exists()
        }
    }
}

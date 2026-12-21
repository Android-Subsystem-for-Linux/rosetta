package com.github.asl.sys.tpm

import android.system.Os
import android.system.OsConstants
import androidx.core.util.AtomicFile
import com.github.asl.foundation.KeyStoreEnvelope
import com.github.asl.parcel.tpm.TpmArguments
import java.io.File
import java.io.FileNotFoundException

/**
 * AndroidKeyStore-backed NVRAM and checkpoint snapshot store implementing UniFFI [TpmStateStore].
 *
 * Runtime blobs (`permall`, etc.) are sealed under the target's per-instance AES-256-GCM key and
 * stored atomically at `0600` under `<stateDir>/<blob>.bin`. Hot checkpoint snapshots are sealed
 * and unsealed under the device-global snapshot key [TpmPaths.CHECKPOINT_KEY_ALIAS].
 */
internal class EncryptedTpmStateStore(
    private val target: TpmPaths.PersistentTarget,
    private val envelope: KeyStoreEnvelope = KeyStoreEnvelope(),
    private val readFile: (File) -> ByteArray? = ::readAtomicOrNull,
    private val writeFile: (File, ByteArray) -> Unit = ::writeAtomic0600,
    private val deleteFile: (File) -> Boolean = ::deleteAtomic,
) : TpmStateStore {
    fun prepareKeys() {
        envelope.ensureKey(target.keyAlias)
        envelope.ensureKey(TpmPaths.CHECKPOINT_KEY_ALIAS)
    }

    override fun load(name: String): ByteArray? = wrapError("load($name)") {
        val file = blobFile(name)
        val raw = readFile(file) ?: return@wrapError null
        envelope.unseal(target.keyAlias, raw, blobAad(name))
    }

    override fun store(name: String, data: ByteArray) = wrapError("store($name)") {
        val file = blobFile(name)
        val sealed = envelope.seal(target.keyAlias, data, blobAad(name))
        writeFile(file, sealed)
    }

    override fun delete(name: String, mustExist: Boolean) = wrapError("delete($name)") {
        val file = blobFile(name)
        val deleted = deleteFile(file)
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
        private fun readAtomicOrNull(file: File): ByteArray? = try {
            AtomicFile(file).readFully()
        } catch (_: FileNotFoundException) {
            null
        }

        private fun deleteAtomic(file: File): Boolean {
            val backupFile = File("${file.path}.bak")
            val newFile = File("${file.path}.new")
            val existed = file.exists() || backupFile.exists() || newFile.exists()
            AtomicFile(file).delete()
            return existed && !file.exists() && !backupFile.exists() && !newFile.exists()
        }

        private fun writeAtomic0600(file: File, bytes: ByteArray) {
            val parent = file.parentFile
            if (parent != null && !parent.isDirectory) {
                check(parent.mkdirs() || parent.isDirectory) {
                    "Cannot create TPM state directory ${parent.path}"
                }
                Os.chmod(parent.path, OsConstants.S_IRWXU)
            }
            val atomic = AtomicFile(file)
            val stream = atomic.startWrite()
            try {
                Os.fchmod(stream.fd, OsConstants.S_IRUSR or OsConstants.S_IWUSR)
                stream.write(bytes)
                atomic.finishWrite(stream)
            } catch (error: Throwable) {
                atomic.failWrite(stream)
                throw error
            }
        }
    }
}

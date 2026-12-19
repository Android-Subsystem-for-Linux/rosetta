package com.github.asl.sys.tpm

import android.content.Context
import android.util.Log
import com.github.asl.foundation.KeyStoreEnvelope
import com.github.asl.parcel.tpm.TpmContainerCleaner
import com.google.auto.service.AutoService

/**
 * Purges anonymous per-container encrypted TPM state and its AndroidKeyStore wrapping key when
 * Docker removes the container (`docker rm`). Named TPM instances (`dev.asl.tpm.name`) are left
 * intact for reuse across container recreations.
 */
@AutoService(TpmContainerCleaner::class)
class TpmContainerCleanerImpl : TpmContainerCleaner {
    private val envelope = KeyStoreEnvelope()

    override fun deleteContainerState(context: Context, containerId: String) {
        if (containerId.isEmpty()) return
        val target = TpmPaths.containerPersistentTarget(context.dataDir, containerId)
        if (target.stateDir.exists()) {
            target.stateDir.deleteRecursively()
        }
        runCatching { envelope.deleteKey(target.keyAlias) }
            .onFailure { error ->
                Log.w(TAG, "Deleting TPM KeyStore alias ${target.keyAlias} failed", error)
            }
    }

    private companion object {
        const val TAG = "AslTpm"
    }
}

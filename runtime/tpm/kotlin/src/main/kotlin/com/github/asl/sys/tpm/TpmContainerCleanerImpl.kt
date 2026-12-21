package com.github.asl.sys.tpm

import android.content.Context
import android.util.Log
import com.github.asl.foundation.KeyStoreEnvelope
import com.github.asl.parcel.tpm.TpmContainerCleaner
import com.google.auto.service.AutoService
import java.io.File

/**
 * Purges anonymous per-container encrypted TPM state, runtime socket directory, and its
 * AndroidKeyStore wrapping key when Docker removes the container (`docker rm`). Named TPM
 * instances (`dev.asl.tpm.name`) are left intact for reuse across container recreations.
 */
@AutoService(TpmContainerCleaner::class)
class TpmContainerCleanerImpl internal constructor(private val envelope: KeyStoreEnvelope) :
    TpmContainerCleaner {
    constructor() : this(KeyStoreEnvelope())

    override fun deleteContainerState(context: Context, containerId: String) {
        deleteContainerState(context.dataDir, containerId)
    }

    internal fun deleteContainerState(dataDir: File, containerId: String) {
        if (containerId.isEmpty()) return
        val target = TpmPaths.containerPersistentTarget(dataDir, containerId)
        if (target.stateDir.exists()) {
            target.stateDir.deleteRecursively()
        }
        val socketDir = TpmPaths.socketDirectory(dataDir, containerId)
        if (socketDir.exists()) {
            socketDir.deleteRecursively()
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

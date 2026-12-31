package com.github.asl.sys.tpm

import android.util.Log
import com.github.asl.container.ContainerAnnotations
import com.github.asl.container.ContainerDriver
import com.github.asl.container.DriverPlan
import com.github.asl.container.SingletonDispatcher
import com.github.asl.foundation.os.KeyStoreEnvelope
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.parcel.process.EmployeeRequest
import com.google.auto.service.AutoService
import java.io.File

/**
 * Container driver for virtual TPM 2.0: launches a per-container [TpmService] Employee and purges
 * anonymous per-container encrypted TPM state, runtime socket directory, and its AndroidKeyStore
 * wrapping key when Docker removes the container (`docker rm`). Named TPM instances
 * (`dev.asl.tpm.name`) are left intact for reuse across container recreations.
 */
@AutoService(ContainerDriver::class)
class TpmDriver : ContainerDriver {
    private val envelope = KeyStoreEnvelope()

    override val id: String = "tpm"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? {
        if (!ContainerDriver.requireEnabled(
                annotations = annotations,
                key = ContainerAnnotations.TPM,
                isSubcontainer = isSubcontainer,
                companionKey = ContainerAnnotations.TPM_NAME,
            )
        ) {
            return null
        }
        return DriverPlan.PerContainer(
            EmployeeRequest(
                type = TpmService.TYPE,
                arguments = TpmArguments(containerId, annotations[ContainerAnnotations.TPM_NAME]),
                name = "tpm:$containerId",
            ),
        )
    }

    override fun onContainerRemoved(containerId: String, dispatcher: SingletonDispatcher) {
        val removed = deleteContainerDirectories(ProcessContext.application.dataDir, containerId)
            ?: return
        runCatching { envelope.deleteKey(removed.keyAlias) }
            .onFailure { error ->
                Log.w(TAG, "Deleting TPM KeyStore alias ${removed.keyAlias} failed", error)
            }
    }

    companion object {
        private const val TAG = "AslTpm"

        internal fun deleteContainerDirectories(
            dataDir: File,
            containerId: String,
        ): TpmPaths.PersistentTarget? {
            if (containerId.isEmpty()) return null
            val target = TpmPaths.containerPersistentTarget(dataDir, containerId)
            val socketDir = TpmPaths.socketDirectory(dataDir, containerId)
            if (!target.stateDir.exists() && !socketDir.exists()) return null
            if (target.stateDir.exists()) {
                target.stateDir.deleteRecursively()
            }
            if (socketDir.exists()) {
                socketDir.deleteRecursively()
            }
            return target
        }
    }
}

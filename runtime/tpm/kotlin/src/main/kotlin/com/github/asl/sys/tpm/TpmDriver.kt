package com.github.asl.sys.tpm

import android.util.Log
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
class TpmDriver internal constructor(private val envelope: KeyStoreEnvelope) : ContainerDriver {
    constructor() : this(KeyStoreEnvelope())

    override val id: String = "tpm"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? {
        if (!ContainerDriver.requireEnabled(
                annotations = annotations,
                key = ANNOTATION,
                isSubcontainer = isSubcontainer,
                companionKey = NAME_ANNOTATION,
            )
        ) {
            return null
        }
        return DriverPlan.PerContainer(
            EmployeeRequest(
                type = TpmService.TYPE,
                arguments = TpmArguments(containerId, annotations[NAME_ANNOTATION]),
                name = "tpm:$containerId",
            ),
        )
    }

    override fun onContainerRemoved(containerId: String, dispatcher: SingletonDispatcher) {
        deleteContainerState(ProcessContext.application.dataDir, containerId)
    }

    internal fun deleteContainerState(dataDir: File, containerId: String) {
        if (containerId.isEmpty()) return
        val target = TpmPaths.containerPersistentTarget(dataDir, containerId)
        val socketDir = TpmPaths.socketDirectory(dataDir, containerId)
        if (!target.stateDir.exists() && !socketDir.exists()) return
        if (target.stateDir.exists()) {
            target.stateDir.deleteRecursively()
        }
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
        const val ANNOTATION = "dev.asl.tpm"
        const val NAME_ANNOTATION = "dev.asl.tpm.name"
    }
}

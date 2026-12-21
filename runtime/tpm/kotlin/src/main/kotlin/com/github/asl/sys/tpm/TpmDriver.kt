package com.github.asl.sys.tpm

import android.content.Context
import android.util.Log
import com.github.asl.foundation.KeyStoreEnvelope
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.DriverPlan
import com.google.auto.service.AutoService
import java.io.File

/**
 * Container driver for virtual TPM 2.0: launches a per-container [TpmTrade] Employee and purges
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
        val stateName = annotations[NAME_ANNOTATION]
        val enabled = when (val raw = annotations[ANNOTATION]) {
            "true" -> true
            "false", null -> false
            else -> throw IllegalArgumentException("Invalid $ANNOTATION value: $raw")
        }
        if (!enabled) {
            require(stateName == null) { "$NAME_ANNOTATION requires $ANNOTATION=true" }
            return null
        }
        require(!isSubcontainer) { "Subcontainers cannot enable $ANNOTATION" }
        return DriverPlan.PerContainer(
            EmployeeRequest(
                trade = TpmTrade.KEY,
                arguments = TpmArguments(containerId, stateName),
                name = "tpm:$containerId",
            ),
        )
    }

    override fun onContainerRemoved(context: Context, containerId: String) {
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
        const val ANNOTATION = "dev.asl.tpm"
        const val NAME_ANNOTATION = "dev.asl.tpm.name"
    }
}

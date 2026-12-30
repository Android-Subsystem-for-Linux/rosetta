package com.github.asl.sys.tpm

import android.content.Context
import com.github.asl.container.ContainerPaths
import com.github.asl.foundation.io.HexIds
import java.io.File

/**
 * Deterministic host socket, persistent encrypted NVRAM directory, and AndroidKeyStore alias
 * derivation shared by [TpmService] and [TpmDriver].
 *
 * Socket path matches `framework/container/go/mountspec.ContainerSocketDir`:
 * `<dataDir>/run/tpm/<sha256(containerId)[0..16]>/tpm`.
 */
object TpmPaths {
    data class PersistentTarget(val stateDir: File, val keyAlias: String, val aadPrefix: String)

    const val CHECKPOINT_KEY_ALIAS = "asl.tpm.checkpoint.v1"
    val CHECKPOINT_AAD: ByteArray = CHECKPOINT_KEY_ALIAS.toByteArray(Charsets.UTF_8)

    private const val BUCKET_CONTAINER = "c"
    private const val BUCKET_NAMED = "n"

    fun socketDirectory(dataDir: File, containerId: String): File =
        ContainerPaths.containerSocketDirectory(dataDir, "tpm", containerId)

    fun socketFile(context: Context, containerId: String): File =
        File(socketDirectory(context.dataDir, containerId), "tpm")

    fun persistentTarget(dataDir: File, arguments: TpmArguments): PersistentTarget {
        val stateName = arguments.stateName
        return if (stateName == null) {
            containerPersistentTarget(dataDir, arguments.containerId)
        } else {
            val hash = HexIds.sha256Hex32(stateName)
            PersistentTarget(
                stateDir = File(dataDir, "tpm/$BUCKET_NAMED/$hash"),
                keyAlias = "asl.tpm.$BUCKET_NAMED.$hash",
                aadPrefix = "$BUCKET_NAMED:$hash",
            )
        }
    }

    fun containerPersistentTarget(dataDir: File, containerId: String): PersistentTarget {
        require(containerId.isNotEmpty()) { "containerId must not be empty" }
        val hash = HexIds.sha256Hex32(containerId)
        return PersistentTarget(
            stateDir = File(dataDir, "tpm/$BUCKET_CONTAINER/$hash"),
            keyAlias = "asl.tpm.$BUCKET_CONTAINER.$hash",
            aadPrefix = "$BUCKET_CONTAINER:$hash",
        )
    }
}

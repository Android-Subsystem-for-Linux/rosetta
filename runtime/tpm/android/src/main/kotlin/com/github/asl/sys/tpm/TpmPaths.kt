package com.github.asl.sys.tpm

import android.content.Context
import com.github.asl.parcel.tpm.TpmArguments
import java.io.File
import java.security.MessageDigest

/**
 * Deterministic host socket, persistent encrypted NVRAM directory, and AndroidKeyStore alias
 * derivation shared by [TpmTrade] and [TpmContainerCleanerImpl].
 *
 * Socket path matches `runtime/core/sentry/pkg/engine/runtime.go`:
 * `<dataDir>/run/tpm/<sha256(containerId)[0..16]>/tpm`.
 */
object TpmPaths {
    data class PersistentTarget(val stateDir: File, val keyAlias: String, val aadPrefix: String)

    const val CHECKPOINT_KEY_ALIAS = "asl.tpm.checkpoint.v1"
    val CHECKPOINT_AAD: ByteArray = CHECKPOINT_KEY_ALIAS.toByteArray(Charsets.UTF_8)

    private const val BUCKET_CONTAINER = "c"
    private const val BUCKET_NAMED = "n"
    private const val SOCKET_HASH_BYTES = 8
    private const val STATE_HASH_BYTES = 16

    fun socketDirectory(dataDir: File, containerId: String): File {
        require(containerId.isNotEmpty()) { "containerId must not be empty" }
        val shortHash = sha256Hex(containerId, SOCKET_HASH_BYTES)
        return File(dataDir, "run/tpm/$shortHash")
    }

    fun socketFile(context: Context, containerId: String): File =
        File(socketDirectory(context.dataDir, containerId), "tpm")

    fun persistentTarget(dataDir: File, arguments: TpmArguments): PersistentTarget {
        val stateName = arguments.stateName
        return if (stateName == null) {
            containerPersistentTarget(dataDir, arguments.containerId)
        } else {
            val hash = sha256Hex(stateName, STATE_HASH_BYTES)
            PersistentTarget(
                stateDir = File(dataDir, "tpm/$BUCKET_NAMED/$hash"),
                keyAlias = "asl.tpm.$BUCKET_NAMED.$hash",
                aadPrefix = "$BUCKET_NAMED:$hash",
            )
        }
    }

    fun containerPersistentTarget(dataDir: File, containerId: String): PersistentTarget {
        require(containerId.isNotEmpty()) { "containerId must not be empty" }
        val hash = sha256Hex(containerId, STATE_HASH_BYTES)
        return PersistentTarget(
            stateDir = File(dataDir, "tpm/$BUCKET_CONTAINER/$hash"),
            keyAlias = "asl.tpm.$BUCKET_CONTAINER.$hash",
            aadPrefix = "$BUCKET_CONTAINER:$hash",
        )
    }

    fun employeeName(containerId: String): String = "tpm:$containerId"

    private fun sha256Hex(input: String, numBytes: Int): String =
        MessageDigest.getInstance("SHA-256")
            .digest(input.toByteArray(Charsets.UTF_8))
            .toHexString(0, numBytes)
}

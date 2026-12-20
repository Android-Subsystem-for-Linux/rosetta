package com.github.asl.parcel.tpm

import android.content.Context

/**
 * Optional SPI implemented by `runtime/tpm/android` so container removal (`docker rm`) can purge
 * per-container encrypted TPM state and its AndroidKeyStore wrapping key without coupling
 * `runtime/engine/android` to the TPM implementation.
 */
interface TpmContainerCleaner {
    fun deleteContainerState(context: Context, containerId: String)
}

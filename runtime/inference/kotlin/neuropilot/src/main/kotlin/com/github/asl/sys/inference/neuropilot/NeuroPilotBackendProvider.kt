// Licensed under GNU AGPL-3.0 with the Hardware Acceleration Runtime Linking Exception;
// see LICENSE and LICENSE-EXCEPTION in the repository root.

package com.github.asl.sys.inference.neuropilot

import android.content.Context
import android.system.Os
import android.util.Log
import com.github.asl.foundation.os.DeviceSocInfo
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import com.github.asl.sys.inference.backend.PreparedBackend
import com.github.asl.sys.inference.backend.VendorBackendSupport
import com.google.auto.service.AutoService

/**
 * MediaTek NeuroPilot inference backend SPI implementation shipped inside optional
 * `split_inference_neuropilot` (excluded from the monolithic APK; see `LICENSE-EXCEPTION`).
 *
 * Follows the upstream `onnxruntime-ep-neuropilot` v0.4.0 plugin wiring: verifies the on-device
 * Neuron adapter (`libneuronusdk_adapter.mtk.so`), preloads the sibling `libneuron_op_capability.so`
 * from the split classloader, delegates NPU device checks (`mtk-dsp` / `mtk-mdla`) and default
 * options directly to `libonnxruntime_providers_neuropilot.so`, and enables standard ORT
 * EPContext caching.
 */
@AutoService(InferenceBackendProvider::class)
class NeuroPilotBackendProvider : InferenceBackendProvider {
    override val id: String = BACKEND_ID
    override val priority: Int = BACKEND_PRIORITY

    override fun prepare(context: Context): PreparedBackend? {
        if (!VendorBackendSupport.tryLoadSystemLibrary(NEURON_ADAPTER_LIB, TAG)) {
            return null
        }
        val providerPath = VendorBackendSupport.findNativeLibrary(
            NeuroPilotBackendProvider::class.java,
            ORT_NEUROPILOT_PROVIDER_LIB,
        )
        if (providerPath == null) {
            Log.w(TAG, "NeuroPilot provider library missing in split classloader")
            return null
        }
        if (!VendorBackendSupport.preloadLibraries(
                anchorClass = NeuroPilotBackendProvider::class.java,
                libBaseNames = PRELOAD_LIBS,
                tag = TAG,
            )
        ) {
            return null
        }

        // Upstream EPContext compilation stages temporary `.dla` files via
        // `std::filesystem::temp_directory_path()`, which falls back to non-existent `/tmp` on
        // Android unless `TMPDIR` is populated (and fails on blank `TMPDIR`).
        ensureTmpDirEnv(
            existing = Os.getenv(TMPDIR_ENV),
            fallbackDir = context.cacheDir.apply { mkdirs() }.absolutePath,
            setEnv = { value -> Os.setenv(TMPDIR_ENV, value, true) },
        )

        val socModel = DeviceSocInfo.socModel()
        val cacheDir = VendorBackendSupport.epContextCacheDir(
            context = context,
            vendorId = BACKEND_ID,
            sdkVersion = NEUROPILOT_EP_VERSION,
            socModel = socModel,
        )
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "Prepared NeuroPilot backend (soc=$socModel, epContextCache=${cacheDir.absolutePath})",
            )
        }
        return PreparedBackend(
            id = BACKEND_ID,
            epName = ORT_EP_NAME,
            libraryPath = providerPath,
            priority = BACKEND_PRIORITY,
            options = emptyMap(),
            epContextCacheDir = cacheDir.absolutePath,
        )
    }

    internal companion object {
        const val TAG = "AslInferenceNeuroPilot"
        const val BACKEND_ID = "neuropilot"
        const val BACKEND_PRIORITY = 90
        const val ORT_EP_NAME = "NeuroPilotExecutionProvider"
        const val NEUROPILOT_EP_VERSION = "0.4.0"
        const val NEURON_ADAPTER_LIB = "neuronusdk_adapter.mtk"
        const val ORT_NEUROPILOT_PROVIDER_LIB = "onnxruntime_providers_neuropilot"
        const val TMPDIR_ENV = "TMPDIR"
        val PRELOAD_LIBS = listOf("neuron_op_capability")

        internal fun ensureTmpDirEnv(
            existing: String?,
            fallbackDir: String,
            setEnv: (String) -> Unit,
        ) {
            if (existing.isNullOrBlank() && fallbackDir.isNotBlank()) {
                setEnv(fallbackDir)
            }
        }
    }
}

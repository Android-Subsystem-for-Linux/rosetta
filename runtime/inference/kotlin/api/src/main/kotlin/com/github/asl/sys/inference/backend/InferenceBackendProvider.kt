package com.github.asl.sys.inference.backend

import android.content.Context

/**
 * SPI implemented by optional vendor inference Split APKs (e.g. Qualcomm QNN, MediaTek NeuroPilot)
 * and discovered via `ApkServiceLoader` by `InferenceService`.
 */
interface InferenceBackendProvider {
    /** Short stable backend identifier (e.g. `"qnn"`, `"neuropilot"`). */
    val id: String

    /** Selection priority (higher wins when a container requests `backend=auto`). */
    val priority: Int

    /**
     * Probes device support, unpacks any vendor runtime assets, preloads native libraries in this
     * split's classloader, and returns a [PreparedBackend] descriptor — or `null` if unavailable.
     */
    fun prepare(context: Context): PreparedBackend?
}

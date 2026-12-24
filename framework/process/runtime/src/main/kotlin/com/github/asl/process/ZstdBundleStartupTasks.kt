package com.github.asl.process

import com.github.asl.foundation.io.ZstdBundles
import com.github.asl.startup.Processes
import com.github.asl.startup.Task
import com.github.asl.startup.Trigger
import com.github.asl.startup.Triggers

/**
 * Declarative startup extraction of all installed [com.github.asl.foundation.io.ZstdBundle] SPIs.
 *
 * Triggered in both the main UI process and `:boss` (deduplicated across processes by per-bundle
 * `FileChannel.lock()` and `.ready` markers) and awaited before startup completes.
 */
object ZstdBundleStartupTasks {
    const val TASK_EXTRACT = "zstd_bundles"

    @Task(name = TASK_EXTRACT, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN, ":boss"])
    suspend fun extractBundles() {
        ZstdBundles.extractAll()
    }
}

package com.github.asl.rosetta

import com.github.asl.foundation.io.ZstdBundles
import com.github.asl.startup.FailurePolicy
import com.github.asl.startup.Task
import com.github.asl.startup.Trigger
import com.github.asl.startup.Triggers
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Rosetta-owned startup tasks executed inside the `:supervisor` process. */
object RosettaSupervisorStartupTasks {
    const val TASK_PRUNE_ZSTD_BUNDLES = "rosetta_prune_zstd_bundles"

    @Task(name = TASK_PRUNE_ZSTD_BUNDLES, failurePolicy = FailurePolicy.ISOLATE)
    @Trigger(Triggers.STARTUP, processes = [":supervisor"])
    suspend fun pruneOrphanZstdBundles() = withContext(Dispatchers.IO) {
        ZstdBundles.pruneOrphans()
    }
}

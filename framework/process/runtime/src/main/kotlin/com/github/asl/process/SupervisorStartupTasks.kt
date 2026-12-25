package com.github.asl.process

import android.content.Context
import android.provider.Settings
import com.github.asl.foundation.io.ZstdBundles
import com.github.asl.startup.FailurePolicy
import com.github.asl.startup.Task
import com.github.asl.startup.Trigger
import com.github.asl.startup.Triggers
import dagger.hilt.android.qualifiers.ApplicationContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Declarative startup tasks executed only in the `:supervisor` process. */
object SupervisorStartupTasks {
    const val TASK_DATABASE = "supervisor_database"
    const val TASK_PRUNE_ZSTD_BUNDLES = "supervisor_prune_zstd_bundles"

    @Task(name = TASK_DATABASE, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [":supervisor"])
    suspend fun openDatabase(
        @ApplicationContext context: Context,
        slotHandoff: EmployeeSlotHandoff,
    ): SupervisorDatabase = withContext(Dispatchers.IO) {
        val database = SupervisorDatabase.open(context)
        try {
            if (database.enterDeviceBoot(
                    Settings.Global.getInt(context.contentResolver, Settings.Global.BOOT_COUNT),
                )
            ) {
                slotHandoff.clearAll()
            }
            database
        } catch (error: Throwable) {
            database.close()
            throw error
        }
    }

    @Task(name = TASK_PRUNE_ZSTD_BUNDLES, failurePolicy = FailurePolicy.ISOLATE)
    @Trigger(Triggers.STARTUP, processes = [":supervisor"])
    suspend fun pruneOrphanZstdBundles() = withContext(Dispatchers.IO) {
        ZstdBundles.pruneOrphans()
    }
}

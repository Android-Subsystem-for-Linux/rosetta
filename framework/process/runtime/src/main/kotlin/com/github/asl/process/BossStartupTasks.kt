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

/** Declarative startup tasks executed only in the `:boss` process. */
object BossStartupTasks {
    const val TASK_DATABASE = "boss_database"
    const val TASK_PRUNE_ZSTD_BUNDLES = "boss_prune_zstd_bundles"

    @Task(name = TASK_DATABASE, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [":boss"])
    suspend fun openDatabase(
        @ApplicationContext context: Context,
        slotHandoff: EmployeeSlotHandoff,
    ): BossDatabase = withContext(Dispatchers.IO) {
        val database = BossDatabase.open(context)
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
    @Trigger(Triggers.STARTUP, processes = [":boss"])
    suspend fun pruneOrphanZstdBundles() = withContext(Dispatchers.IO) {
        ZstdBundles.pruneOrphans()
    }
}

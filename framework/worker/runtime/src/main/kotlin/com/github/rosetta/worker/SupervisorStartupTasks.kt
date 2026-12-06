package com.github.rosetta.worker

import android.content.Context
import android.provider.Settings
import com.github.rosetta.startup.Task
import com.github.rosetta.startup.Trigger
import com.github.rosetta.startup.Triggers
import dagger.hilt.android.qualifiers.ApplicationContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Declarative startup tasks executed only in the `:supervisor` process. */
object SupervisorStartupTasks {
    const val TASK_DATABASE = "supervisor_database"
    const val TASK_ASSET_CLEANUP = "supervisor_asset_cleanup"

    @Task(name = TASK_DATABASE, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [":supervisor"])
    suspend fun openDatabase(@ApplicationContext context: Context): SupervisorDatabase =
        withContext(Dispatchers.IO) {
            val database = SupervisorDatabase.open(context)
            try {
                database.enterDeviceBoot(
                    Settings.Global.getInt(context.contentResolver, Settings.Global.BOOT_COUNT),
                )
                database
            } catch (error: Throwable) {
                database.close()
                throw error
            }
        }

    @Task(name = TASK_ASSET_CLEANUP, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [":supervisor"])
    suspend fun cleanupAssetStaging(@ApplicationContext context: Context) =
        withContext(Dispatchers.IO) {
            SupervisorAssetFiles.cleanStaging(context)
        }
}

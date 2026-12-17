package com.github.asl.process

import android.content.Context
import android.provider.Settings
import com.github.asl.startup.Task
import com.github.asl.startup.Trigger
import com.github.asl.startup.Triggers
import dagger.hilt.android.qualifiers.ApplicationContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Declarative startup tasks executed only in the `:boss` process. */
object BossStartupTasks {
    const val TASK_DATABASE = "boss_database"
    const val TASK_ASSET_CLEANUP = "boss_asset_cleanup"

    @Task(name = TASK_DATABASE, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [":boss"])
    suspend fun openDatabase(@ApplicationContext context: Context): BossDatabase =
        withContext(Dispatchers.IO) {
            val database = BossDatabase.open(context)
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
    @Trigger(Triggers.STARTUP, processes = [":boss"])
    suspend fun cleanupAssetStaging(@ApplicationContext context: Context) =
        withContext(Dispatchers.IO) {
            BossAssetFiles.cleanStaging(context)
        }
}

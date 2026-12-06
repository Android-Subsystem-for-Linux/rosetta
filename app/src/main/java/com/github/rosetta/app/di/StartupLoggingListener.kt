package com.github.rosetta.app.di

import android.content.Context
import android.content.pm.ApplicationInfo
import android.util.Log
import com.github.rosetta.startup.StartupListener
import com.github.rosetta.startup.StartupStats
import com.github.rosetta.startup.diagnostics.StartupReportFormatter

/** Logs the startup DAG summary and critical path for each trigger run. */
internal class StartupLoggingListener(context: Context) : StartupListener {
    private val debuggable =
        (context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0

    override fun onTriggerComplete(stats: StartupStats) {
        if (stats.tasks.isEmpty()) return
        if (debuggable) {
            Log.i(TAG, "\n${StartupReportFormatter.formatSummary(stats)}")
        } else {
            val ms = stats.totalDuration.inWholeMilliseconds
            Log.i(
                TAG,
                "Startup[${stats.trigger}] on ${stats.processName}: " +
                    "${stats.tasks.size} tasks in ${ms}ms",
            )
        }
    }

    private companion object {
        const val TAG = "RosettaStartup"
    }
}

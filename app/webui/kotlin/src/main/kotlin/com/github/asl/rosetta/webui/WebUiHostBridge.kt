package com.github.asl.rosetta.webui

import android.app.ActivityManager
import android.content.Context
import com.github.asl.rosetta.webui.gobind.webui.Host
import com.github.asl.rosetta.webui.gobind.webui.MemoryInfo

/** Bridges Android host memory queries to the Go webui runtime without `/proc/meminfo` reliance. */
internal class WebUiHostBridge internal constructor(
    private val activityManagerProvider: () -> ActivityManager?,
    private val memoryInfoReader: (ActivityManager) -> MemoryInfo = ::readFromActivityManager,
) : Host {
    constructor(context: Context) : this(
        activityManagerProvider = {
            context.applicationContext.getSystemService(ActivityManager::class.java)
        },
    )

    override fun memoryInfo(): MemoryInfo {
        val manager = activityManagerProvider()
            ?: return MemoryInfo(totalBytes = 0L, availBytes = 0L)
        return memoryInfoReader(manager)
    }

    private companion object {
        fun readFromActivityManager(manager: ActivityManager): MemoryInfo {
            val info = ActivityManager.MemoryInfo()
            manager.getMemoryInfo(info)
            return MemoryInfo(totalBytes = info.totalMem, availBytes = info.availMem)
        }
    }
}

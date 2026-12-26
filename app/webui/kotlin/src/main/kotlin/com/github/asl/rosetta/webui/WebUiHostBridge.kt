package com.github.asl.rosetta.webui

import android.app.ActivityManager
import android.content.Context
import com.github.asl.rosetta.webui.gobind.webui.Host
import com.github.asl.rosetta.webui.gobind.webui.MemoryInfo

/** Bridges Android host memory queries to the Go webui runtime without `/proc/meminfo` reliance. */
internal class WebUiHostBridge internal constructor(
    private val memoryInfoProvider: () -> MemoryInfo,
) : Host {
    constructor(context: Context) : this(
        memoryInfoProvider = {
            val manager = context.applicationContext.getSystemService(ActivityManager::class.java)
            if (manager == null) {
                MemoryInfo(totalBytes = 0L, availBytes = 0L)
            } else {
                val info = ActivityManager.MemoryInfo()
                manager.getMemoryInfo(info)
                MemoryInfo(totalBytes = info.totalMem, availBytes = info.availMem)
            }
        },
    )

    override fun memoryInfo(): MemoryInfo = memoryInfoProvider()
}

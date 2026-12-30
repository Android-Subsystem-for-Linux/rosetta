package com.github.asl.rosetta.webui

import android.app.ActivityManager
import android.content.Context
import android.os.Process
import android.system.Os
import android.system.OsConstants
import com.github.asl.rosetta.webui.gobind.webui.Host
import com.github.asl.rosetta.webui.gobind.webui.MemoryInfo
import com.github.asl.rosetta.webui.gobind.webui.ProcessCPUInfo

/** Bridges Android host memory and same-UID process queries without restricted `/proc` reliance. */
internal class WebUiHostBridge(context: Context) : Host {
    private val activityManager =
        context.applicationContext.getSystemService(ActivityManager::class.java)
    private val clockTicks =
        Os.sysconf(OsConstants._SC_CLK_TCK).takeIf { it > 0L } ?: DEFAULT_CLOCK_TICKS

    override fun memoryInfo(): MemoryInfo {
        val manager = activityManager ?: return MemoryInfo(totalBytes = 0L, availBytes = 0L)
        val info = ActivityManager.MemoryInfo()
        manager.getMemoryInfo(info)
        return MemoryInfo(totalBytes = info.totalMem, availBytes = info.availMem)
    }

    override fun processCPUInfo(): ProcessCPUInfo {
        val manager = activityManager
            ?: return ProcessCPUInfo(processIDs = emptyList(), clockTicks = clockTicks)
        val myUid = Process.myUid()
        val pids = manager.runningAppProcesses
            .orEmpty()
            .asSequence()
            .filter { it.uid == myUid && it.pid > 0 }
            .map { it.pid }
            .distinct()
            .toList()
        return ProcessCPUInfo(processIDs = pids, clockTicks = clockTicks)
    }

    private companion object {
        const val DEFAULT_CLOCK_TICKS = 100L
    }
}

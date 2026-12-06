package com.github.rosetta.startup.process

import android.app.ActivityManager
import android.app.Application
import android.content.Context
import android.os.Build
import android.os.Process
import java.io.File

/** Resolves the current Android process name with minimal cold-start overhead. */
object ProcessResolver {
    /**
     * Returns the current process name using [Application.getProcessName] on API 28+,
     * `/proc/self/cmdline` on API 26–27, and [ActivityManager] as a final fallback.
     */
    fun currentProcessName(context: Context): String {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            runCatching { Application.getProcessName() }
                .getOrNull()
                ?.takeIf { it.isNotBlank() }
                ?.let { return it }
        }
        readProcCmdline()?.takeIf { it.isNotBlank() }?.let { return it }
        return readFromActivityManager(context) ?: context.packageName
    }

    private fun readProcCmdline(): String? = runCatching {
        File("/proc/self/cmdline")
            .readText(Charsets.UTF_8)
            .substringBefore('\u0000')
            .trim()
    }.getOrNull()

    private fun readFromActivityManager(context: Context): String? = runCatching {
        val pid = Process.myPid()
        val am = context.getSystemService(ActivityManager::class.java)
        am?.runningAppProcesses?.firstOrNull { it.pid == pid }?.processName
    }.getOrNull()
}

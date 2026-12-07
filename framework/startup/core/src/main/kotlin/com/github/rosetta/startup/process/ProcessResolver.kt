package com.github.rosetta.startup.process

import android.app.Application
import android.content.Context

/** Resolves the current Android process name with minimal cold-start overhead. */
object ProcessResolver {
    /** Returns the current process name via [Application.getProcessName]. */
    fun currentProcessName(context: Context): String =
        Application.getProcessName().takeIf { it.isNotBlank() } ?: context.packageName
}

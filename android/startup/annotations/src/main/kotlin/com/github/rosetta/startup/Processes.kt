package com.github.rosetta.startup

/** Built-in process filter patterns used with [Trigger.processes]. */
object Processes {
    /** Matches only the application's main process (process name equals `packageName`). */
    const val MAIN: String = ""

    /** Matches every process running this application. */
    const val ALL: String = "*"
}

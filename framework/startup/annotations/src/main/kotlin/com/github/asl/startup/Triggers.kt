package com.github.asl.startup

/** Built-in trigger keys used with [Trigger]. */
object Triggers {
    /** Default cold-start trigger key. */
    const val STARTUP: String = "asl.startup"

    /**
     * Marks a task as purely on-demand (dependency-only): executed lazily only when another
     * triggered task depends on it or when awaited explicitly via `awaitTask`.
     */
    const val NONE: String = ""
}

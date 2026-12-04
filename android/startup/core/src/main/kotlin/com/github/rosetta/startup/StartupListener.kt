package com.github.rosetta.startup

/**
 * Lifecycle observer for startup trigger and task execution events.
 *
 * Implementations must be thread-safe, as callbacks may fire concurrently from multiple threads.
 * Exceptions thrown by listeners are isolated so observability hooks never break startup.
 */
interface StartupListener {
    /** Called just before a trigger batch begins launching tasks. */
    fun onTriggerStart(trigger: String, taskNames: List<String>) {}

    /** Called when a task finishes waiting on dependencies and begins executing its own body. */
    fun onTaskStart(trigger: String, taskName: String, threadName: String) {}

    /** Called when a task finishes successfully (or is observed as cached in a trigger batch). */
    fun onTaskComplete(trigger: String, record: TaskRecord) {}

    /** Called when a task fails with an exception or timeout. */
    fun onTaskFailed(trigger: String, record: TaskRecord, error: Throwable) {}

    /** Called after a trigger batch completes and [StartupStats] has been assembled. */
    fun onTriggerComplete(stats: StartupStats) {}
}

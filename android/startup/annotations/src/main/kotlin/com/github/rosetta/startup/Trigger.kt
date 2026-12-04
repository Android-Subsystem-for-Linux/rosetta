package com.github.rosetta.startup

/**
 * Configures when and in which Android processes a [Task] is triggered.
 *
 * If omitted on a `@Task` function, defaults to `value = [Triggers.STARTUP]` and
 * `processes = [Processes.MAIN]`.
 */
@Retention(AnnotationRetention.BINARY)
@Target(AnnotationTarget.FUNCTION)
annotation class Trigger(
    vararg val value: String = [Triggers.STARTUP],
    val processes: Array<String> = [Processes.MAIN],
)

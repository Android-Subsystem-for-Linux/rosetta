package com.github.rosetta.startup

/**
 * Declares a startup task or a dependency on another startup task.
 *
 * On a function: marks a top-level or `object` member function (regular or `suspend`) as a managed
 * startup task. Non-`@Task` parameters are injected from the DI container; `@Task` parameters
 * declare upstream task dependencies and receive their return values with compile-time type safety.
 *
 * On a value parameter: declares an upstream dependency on the task with the given [name].
 */
@Retention(AnnotationRetention.BINARY)
@Target(
    AnnotationTarget.FUNCTION,
    AnnotationTarget.VALUE_PARAMETER,
)
annotation class Task(
    val name: String,
    val failurePolicy: FailurePolicy = FailurePolicy.FAIL_FAST,
    val timeoutMs: Long = 0L,
    val retryOnFailure: Boolean = false,
)

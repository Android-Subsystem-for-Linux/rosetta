package com.github.rosetta.binder.annotations

/**
 * Marks a non-`suspend`, `Unit`-returning method on a [BinderService] interface as fire-and-forget
 * (`IBinder.FLAG_ONEWAY`), delivering no reply or exception back to the caller.
 */
@Target(AnnotationTarget.FUNCTION)
@Retention(AnnotationRetention.BINARY)
annotation class Oneway

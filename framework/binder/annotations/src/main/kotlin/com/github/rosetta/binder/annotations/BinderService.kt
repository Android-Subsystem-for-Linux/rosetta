package com.github.rosetta.binder.annotations

/**
 * Marks a Kotlin interface as a Binder RPC contract.
 *
 * `framework/binder/ksp` generates `<Name>Binder` in the same package with:
 * - `asClient(binder: IBinder): <Name>` (non-blocking proxy for `suspend` / `@Oneway`, sync for regular methods)
 * - `asBinder(impl: <Name>, scope: CoroutineScope): Binder` (or single-arg `asBinder(impl)` when no `suspend` methods exist)
 */
@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.BINARY)
annotation class BinderService

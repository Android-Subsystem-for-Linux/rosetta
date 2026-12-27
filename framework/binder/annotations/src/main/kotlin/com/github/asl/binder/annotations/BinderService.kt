package com.github.asl.binder.annotations

/**
 * Marks a Kotlin interface as a Binder RPC contract.
 *
 * `framework/binder/ksp` generates `<Name>Binder` in the same package (joining enclosing type
 * names for nested interfaces) implementing `BinderServiceDescriptor<<Name>>` with:
 * - `asClient(binder: IBinder): <Name>` (non-blocking proxy for `suspend` / `@Oneway`, sync for regular methods)
 * - `asBinder(impl: <Name>, scope: CoroutineScope): Binder`
 * - for sync-only interfaces (no `suspend` methods): single-arg `asBinder(impl: <Name>): Binder`
 *   and `bind(impl: <Name>): <Name>`
 */
@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.BINARY)
annotation class BinderService

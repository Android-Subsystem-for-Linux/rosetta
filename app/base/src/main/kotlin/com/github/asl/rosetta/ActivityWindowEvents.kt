package com.github.asl.rosetta

/**
 * Bridges Activity-only window lifecycle callbacks missing from AndroidX `ComponentActivity`
 * (`onTopResumedActivityChanged` and `onWindowFocusChanged`) to Activity- and Fragment-scoped
 * consumers via Hilt.
 */
interface ActivityWindowEvents {
    /**
     * Registers a synchronous callback invoked during
     * [android.app.Activity.onTopResumedActivityChanged]. Close the returned handle to unregister.
     */
    fun addOnTopResumedChangedListener(listener: (Boolean) -> Unit): AutoCloseable

    /**
     * Registers a synchronous callback invoked during [android.app.Activity.onWindowFocusChanged].
     * Close the returned handle to unregister.
     */
    fun addOnWindowFocusChangedListener(listener: (Boolean) -> Unit): AutoCloseable
}

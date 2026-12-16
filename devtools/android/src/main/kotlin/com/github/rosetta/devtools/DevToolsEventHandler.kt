package com.github.rosetta.devtools

/** Consumer callback registered with [DevToolsHostChannel] in the main application process. */
fun interface DevToolsEventHandler {
    /** Handles [event] on the main thread; returns `true` when consumed. */
    fun onEvent(event: AppEvent): Boolean
}

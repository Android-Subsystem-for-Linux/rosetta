package com.github.rosetta.arch

/**
 * One extension chosen by a [Role] for its Worker.
 *
 * When [optional] is true, the Worker skips the request if no matching [ExtensionFactory] is
 * packaged in the APK.
 */
data class ExtensionRequest(
    val key: ExtensionKey,
    val arguments: Any = Unit,
    val optional: Boolean = false,
)

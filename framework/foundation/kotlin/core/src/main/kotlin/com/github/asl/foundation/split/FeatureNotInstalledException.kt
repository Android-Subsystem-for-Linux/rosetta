package com.github.asl.foundation.split

/**
 * Thrown when a caller requests an optional feature whose Split APK is not currently installed.
 * Subclasses [UnsupportedOperationException] so `BinderRpc` preserves the error category and
 * message across processes.
 */
class FeatureNotInstalledException(
    val featureId: String,
    val annotation: String,
    message: String = "Optional feature '$featureId' is not installed (requested by $annotation)",
) : UnsupportedOperationException(message)

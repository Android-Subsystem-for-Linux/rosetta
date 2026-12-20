package com.github.asl.gobind

/** Exception thrown when a Go exported function or callback returns a non-cancellation error or panics. */
class GoException(message: String) : RuntimeException(message)

package com.github.asl.rosetta.webui

import com.github.asl.binder.annotations.BinderService

/**
 * Control contract for the standalone `:webui` application process hosting the local dashboard
 * backend. Exposes idempotent startup, zero-password local session minting, and engine status.
 */
@BinderService
interface WebUiControl {
    /** Idempotently starts the Go HTTP server and returns the bound loopback port. */
    suspend fun ensureStarted(dockerSocketPath: String): Int

    /** Mints local administrator `Set-Cookie` headers in memory for the embedded WebView. */
    suspend fun mintLocalSession(): List<String>

    /** Returns local Docker engine status JSON from the backend's active Docker client. */
    suspend fun getEngineStatus(): String
}

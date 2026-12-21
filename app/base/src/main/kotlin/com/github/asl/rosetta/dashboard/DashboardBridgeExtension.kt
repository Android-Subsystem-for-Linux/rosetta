package com.github.asl.rosetta.dashboard

import com.github.asl.process.Boss
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/**
 * Generic SPI for optional feature splits that handle additional `window.rosettaBridge` RPC
 * methods on [DashboardBridge]. Returning `null` means the extension does not handle [method].
 */
interface DashboardBridgeExtension {
    suspend fun dispatch(method: String, params: JsonObject?, boss: Boss): JsonElement?
}

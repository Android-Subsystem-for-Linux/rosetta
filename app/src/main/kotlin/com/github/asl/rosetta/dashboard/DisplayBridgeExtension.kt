package com.github.asl.rosetta.dashboard

import com.github.asl.process.Boss
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject

/**
 * Cross-split SPI implemented by `app/display` so [DashboardBridge] can inspect running KMS
 * display sessions without `base` depending on `runtime/display` or `contracts/parcel/display`.
 */
interface DisplayBridgeExtension {
    suspend fun queryDisplayState(boss: Boss, containerId: String): JsonObject?

    suspend fun listDisplayStates(boss: Boss): JsonArray
}

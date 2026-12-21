package com.github.asl.rosetta.display

import com.github.asl.parcel.display.DisplayState
import com.github.asl.process.Boss
import com.github.asl.rosetta.dashboard.DisplayBridgeExtension
import com.github.asl.sys.display.DisplayControlBinder
import com.github.asl.sys.display.DisplaySockets
import com.github.asl.sys.display.DisplayTrade
import com.google.auto.service.AutoService
import kotlinx.coroutines.CancellationException
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject

/** Queries active KMS display employees over Binder for `DashboardBridge` when `split_display` is installed. */
@AutoService(DisplayBridgeExtension::class)
class DisplayBridgeExtensionImpl : DisplayBridgeExtension {
    @Serializable
    private data class DisplayStatePayload(
        val containerId: String,
        val ready: Boolean,
        val kmsActive: Boolean,
        val surfaceAttached: Boolean,
        val width: Int,
        val height: Int,
        val refreshMhz: Int,
        val gpuVendor: String,
        val gpuRenderer: String,
        val gpuVersion: String,
        val vulkanSupported: Boolean,
        val vulkanDevice: String,
        val vulkanVersion: String,
        val zinkCapable: Boolean,
        val imeActive: Boolean,
    )

    override suspend fun queryDisplayState(boss: Boss, containerId: String): JsonObject? {
        for (name in DisplaySockets.employeeNameCandidates(containerId)) {
            val state = queryDisplayByEmployeeName(boss, name) ?: continue
            return displayStateJson(containerId, state)
        }
        return null
    }

    override suspend fun listDisplayStates(boss: Boss): JsonArray = buildJsonArray {
        val employees = try {
            boss.listEmployees()
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (_: Throwable) {
            emptyList()
        }
        for (info in employees) {
            if (info.trade != DisplayTrade.KEY) continue
            val name = info.name ?: continue
            val state = queryDisplayByEmployeeName(boss, name) ?: continue
            val containerId = DisplaySockets.containerIdFromEmployeeName(name)
            add(displayStateJson(containerId, state))
        }
    }

    private suspend fun queryDisplayByEmployeeName(boss: Boss, name: String): DisplayState? = try {
        val endpoint = boss.find(name)?.endpoint ?: return null
        DisplayControlBinder.asClient(endpoint).state()
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: Throwable) {
        null
    }

    private fun displayStateJson(containerId: String, state: DisplayState): JsonObject =
        JSON.encodeToJsonElement(
            DisplayStatePayload(
                containerId = containerId,
                ready = state.ready,
                kmsActive = state.kmsActive,
                surfaceAttached = state.surfaceAttached,
                width = state.width,
                height = state.height,
                refreshMhz = state.refreshMhz,
                gpuVendor = state.gpuVendor,
                gpuRenderer = state.gpuRenderer,
                gpuVersion = state.gpuVersion,
                vulkanSupported = state.vulkanSupported,
                vulkanDevice = state.vulkanDevice,
                vulkanVersion = state.vulkanVersion,
                zinkCapable = state.zinkCapable,
                imeActive = state.imeActive,
            ),
        ).jsonObject

    private companion object {
        val JSON = Json {
            ignoreUnknownKeys = true
            encodeDefaults = true
        }
    }
}

package com.github.asl.rosetta.display

import com.github.asl.parcel.display.DisplayState
import com.github.asl.process.Boss
import com.github.asl.rosetta.dashboard.DashboardBridgeExtension
import com.github.asl.sys.display.DisplayControlBinder
import com.github.asl.sys.display.DisplaySockets
import com.github.asl.sys.display.DisplayTrade
import com.google.auto.service.AutoService
import kotlinx.coroutines.CancellationException
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/** Handles display inspection RPCs on `DashboardBridge` when `split_display` is installed. */
@AutoService(DashboardBridgeExtension::class)
class DisplayBridgeExtensionImpl : DashboardBridgeExtension {
    override suspend fun dispatch(method: String, params: JsonObject?, boss: Boss): JsonElement? =
        when (method) {
            "getDisplayState" -> {
                val containerId = params?.get("containerId")?.jsonPrimitive?.content
                    ?: error("Missing containerId")
                queryDisplayState(boss, containerId) ?: JsonNull
            }

            "listDisplays" -> listDisplayStates(boss)

            else -> null
        }

    private suspend fun queryDisplayState(boss: Boss, containerId: String): JsonObject? {
        for (name in DisplaySockets.employeeNameCandidates(containerId)) {
            val state = queryDisplayByEmployeeName(boss, name) ?: continue
            return displayStateJson(containerId, state)
        }
        return null
    }

    private suspend fun listDisplayStates(boss: Boss) = buildJsonArray {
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
            add(displayStateJson(DisplaySockets.containerIdFromEmployeeName(name), state))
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
        buildJsonObject {
            put("containerId", containerId)
            put("ready", state.ready)
            put("kmsActive", state.kmsActive)
            put("surfaceAttached", state.surfaceAttached)
            put("width", state.width)
            put("height", state.height)
            put("refreshMhz", state.refreshMhz)
            put("gpuVendor", state.gpuVendor)
            put("gpuRenderer", state.gpuRenderer)
            put("gpuVersion", state.gpuVersion)
            put("vulkanSupported", state.vulkanSupported)
            put("vulkanDevice", state.vulkanDevice)
            put("vulkanVersion", state.vulkanVersion)
            put("zinkCapable", state.zinkCapable)
            put("imeActive", state.imeActive)
        }
}

package com.github.asl.rosetta.display

import com.github.asl.dashboard.display.proto.DisplayBridgeServiceGrpcKt
import com.github.asl.dashboard.display.proto.DisplayStateSnapshot
import com.github.asl.dashboard.display.proto.GetDisplayStateRequest
import com.github.asl.dashboard.display.proto.GetDisplayStateResponse
import com.github.asl.dashboard.display.proto.ListDisplaysResponse
import com.github.asl.parcel.display.DisplayState
import com.github.asl.process.Boss
import com.github.asl.sys.display.DisplayControlBinder
import com.github.asl.sys.display.DisplaySockets
import com.github.asl.sys.display.DisplayTrade
import com.google.protobuf.Empty
import io.grpc.Status
import io.grpc.StatusException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers

/** Implements `asl.dashboard.DisplayBridgeService` when `split_display` is installed. */
class DisplayBridgeServiceImpl(private val boss: Boss) :
    DisplayBridgeServiceGrpcKt.DisplayBridgeServiceCoroutineImplBase(Dispatchers.IO) {
    override suspend fun getDisplayState(request: GetDisplayStateRequest): GetDisplayStateResponse {
        val containerId = request.containerId
        if (containerId.isBlank()) {
            throw StatusException(Status.INVALID_ARGUMENT.withDescription("Missing containerId"))
        }
        val builder = GetDisplayStateResponse.newBuilder()
        DisplaySockets.employeeNameCandidates(containerId)
            .firstNotNullOfOrNull { queryDisplayByEmployeeName(it) }
            ?.let { builder.setState(toProto(containerId, it)) }
        return builder.build()
    }

    override suspend fun listDisplays(request: Empty): ListDisplaysResponse {
        val employees = try {
            boss.listEmployees()
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (_: Throwable) {
            emptyList()
        }
        val builder = ListDisplaysResponse.newBuilder()
        for (info in employees) {
            if (info.trade != DisplayTrade.KEY) continue
            val name = info.name ?: continue
            val state = queryDisplayByEmployeeName(name) ?: continue
            builder.addDisplays(toProto(DisplaySockets.containerIdFromEmployeeName(name), state))
        }
        return builder.build()
    }

    private suspend fun queryDisplayByEmployeeName(name: String): DisplayState? = try {
        val endpoint = boss.find(name)?.endpoint ?: return null
        DisplayControlBinder.asClient(endpoint).state()
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: Throwable) {
        null
    }

    private fun toProto(containerId: String, state: DisplayState): DisplayStateSnapshot =
        DisplayStateSnapshot.newBuilder()
            .setContainerId(containerId)
            .setReady(state.ready)
            .setKmsActive(state.kmsActive)
            .setSurfaceAttached(state.surfaceAttached)
            .setWidth(state.width)
            .setHeight(state.height)
            .setRefreshMhz(state.refreshMhz)
            .setGpuVendor(state.gpuVendor)
            .setGpuRenderer(state.gpuRenderer)
            .setGpuVersion(state.gpuVersion)
            .setVulkanSupported(state.vulkanSupported)
            .setVulkanDevice(state.vulkanDevice)
            .setVulkanVersion(state.vulkanVersion)
            .setZinkCapable(state.zinkCapable)
            .setImeActive(state.imeActive)
            .build()
}

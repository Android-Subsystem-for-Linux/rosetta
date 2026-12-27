package com.github.asl.rosetta.graphics

import com.github.asl.dashboard.display.proto.DisplayBridgeServiceGrpcKt
import com.github.asl.dashboard.display.proto.DisplayStateSnapshot
import com.github.asl.dashboard.display.proto.GetDisplayStateRequest
import com.github.asl.dashboard.display.proto.GetDisplayStateResponse
import com.github.asl.dashboard.display.proto.ListDisplaysResponse
import com.github.asl.parcel.graphics.DisplayState
import com.github.asl.process.Supervisor
import com.github.asl.sys.graphics.GraphicsControlBinder
import com.github.asl.sys.graphics.GraphicsService
import com.github.asl.sys.graphics.GraphicsSockets
import com.google.protobuf.Empty
import io.grpc.Status
import io.grpc.StatusException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers

/** Implements `asl.dashboard.DisplayBridgeService` when `split_graphics` is installed. */
class DisplayBridgeServiceImpl(private val supervisor: Supervisor) :
    DisplayBridgeServiceGrpcKt.DisplayBridgeServiceCoroutineImplBase(Dispatchers.IO) {
    override suspend fun getDisplayState(request: GetDisplayStateRequest): GetDisplayStateResponse {
        val containerId = request.containerId
        if (containerId.isBlank()) {
            throw StatusException(Status.INVALID_ARGUMENT.withDescription("Missing containerId"))
        }
        val builder = GetDisplayStateResponse.newBuilder()
        GraphicsSockets.employeeNameCandidates(containerId, prefixes = listOf("moby:"))
            .firstNotNullOfOrNull { queryDisplayByEmployeeName(it) }
            ?.let { builder.setState(toProto(containerId, it)) }
        return builder.build()
    }

    override suspend fun listDisplays(request: Empty): ListDisplaysResponse {
        val employees = try {
            supervisor.listEmployees()
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (_: Throwable) {
            emptyList()
        }
        val builder = ListDisplaysResponse.newBuilder()
        for (info in employees) {
            if (info.type != GraphicsService.TYPE) continue
            val name = info.name ?: continue
            val state = queryDisplayByEmployeeName(name) ?: continue
            builder.addDisplays(
                toProto(
                    GraphicsSockets.containerIdFromEmployeeName(name, prefixes = listOf("moby:")),
                    state,
                ),
            )
        }
        return builder.build()
    }

    private suspend fun queryDisplayByEmployeeName(name: String): DisplayState? = try {
        val endpoint = supervisor.find(name)?.endpoint ?: return null
        GraphicsControlBinder.asClient(endpoint).state()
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

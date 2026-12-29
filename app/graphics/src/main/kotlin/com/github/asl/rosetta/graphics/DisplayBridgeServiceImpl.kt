package com.github.asl.rosetta.graphics

import android.net.Uri
import android.provider.OpenableColumns
import com.github.asl.dashboard.display.proto.DeleteCustomVulkanDriverRequest
import com.github.asl.dashboard.display.proto.DisplayBridgeServiceGrpcKt
import com.github.asl.dashboard.display.proto.DisplayStateSnapshot
import com.github.asl.dashboard.display.proto.GetDisplayStateRequest
import com.github.asl.dashboard.display.proto.GetDisplayStateResponse
import com.github.asl.dashboard.display.proto.ImportCustomVulkanDriverResponse
import com.github.asl.dashboard.display.proto.ListDisplaysResponse
import com.github.asl.dashboard.display.proto.SetDefaultVulkanDriverRequest
import com.github.asl.dashboard.display.proto.VulkanDriverCatalog as VulkanDriverCatalogProto
import com.github.asl.dashboard.display.proto.VulkanDriverKind
import com.github.asl.dashboard.display.proto.VulkanDriverOption
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.parcel.graphics.DisplayState
import com.github.asl.process.Supervisor
import com.github.asl.sys.graphics.GraphicsControlBinder
import com.github.asl.sys.graphics.GraphicsService
import com.github.asl.sys.graphics.GraphicsSockets
import com.github.asl.sys.graphics.VulkanDriverCatalog
import com.github.asl.sys.graphics.VulkanDriverStore
import com.google.protobuf.Empty
import io.grpc.Status
import io.grpc.StatusException
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers

/** Implements `asl.dashboard.DisplayBridgeService` when `split_graphics` is installed. */
class DisplayBridgeServiceImpl(
    private val supervisor: Supervisor,
    private val pickDocument: suspend (mimeTypes: Array<String>) -> Uri?,
) : DisplayBridgeServiceGrpcKt.DisplayBridgeServiceCoroutineImplBase(Dispatchers.IO) {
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

    override suspend fun getVulkanDrivers(request: Empty): VulkanDriverCatalogProto =
        mapDriverErrors {
            VulkanDriverStore.default().listState().toProto()
        }

    override suspend fun setDefaultVulkanDriver(
        request: SetDefaultVulkanDriverRequest,
    ): VulkanDriverCatalogProto = mapDriverErrors {
        VulkanDriverStore.default().setDefaultDriver(request.driverId).toProto()
    }

    override suspend fun importCustomVulkanDriver(
        request: Empty,
    ): ImportCustomVulkanDriverResponse {
        val uri = pickDocument(arrayOf("*/*"))
            ?: return ImportCustomVulkanDriverResponse.newBuilder().setCancelled(true).build()
        return mapDriverErrors {
            val context = ProcessContext.application
            val (displayName, declaredSize) = queryDocumentMetadata(uri)
            if (declaredSize != null) {
                if (declaredSize == 0L) {
                    throw IllegalArgumentException("Selected driver file '$displayName' is empty")
                }
                if (declaredSize > VulkanDriverCatalog.MAX_IMPORT_BYTES) {
                    throw IllegalArgumentException(
                        "Selected driver file '$displayName' is $declaredSize bytes, exceeding " +
                            "${VulkanDriverCatalog.MAX_IMPORT_BYTES}",
                    )
                }
            }
            val tempFile = File.createTempFile("vulkan-import-", ".tmp", context.cacheDir)
            try {
                copyUriBounded(uri, tempFile, displayName)
                val store = VulkanDriverStore.default(context)
                val record = store.importFromFile(tempFile, displayName)
                val catalog = store.listState()
                val importedOption = catalog.drivers.firstOrNull { it.id == record.id }
                    ?: throw IOException("Imported driver ${record.id} missing from catalog")
                ImportCustomVulkanDriverResponse.newBuilder()
                    .setCancelled(false)
                    .setDriver(importedOption.toProto())
                    .setCatalog(catalog.toProto())
                    .build()
            } finally {
                tempFile.delete()
            }
        }
    }

    override suspend fun deleteCustomVulkanDriver(
        request: DeleteCustomVulkanDriverRequest,
    ): VulkanDriverCatalogProto = mapDriverErrors {
        VulkanDriverStore.default().deleteCustomDriver(request.driverId).toProto()
    }

    private fun queryDocumentMetadata(uri: Uri): Pair<String, Long?> {
        val resolver = ProcessContext.application.contentResolver
        val fallbackName = uri.lastPathSegment?.substringAfterLast('/')?.ifBlank { null }
            ?: "driver.bin"
        val projection = arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
        resolver.query(uri, projection, null, null, null)?.use { cursor ->
            if (!cursor.moveToFirst()) return fallbackName to null
            val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
            val name = if (nameIdx >= 0 && !cursor.isNull(nameIdx)) {
                cursor.getString(nameIdx)?.ifBlank { null } ?: fallbackName
            } else {
                fallbackName
            }
            val size = if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                cursor.getLong(sizeIdx).takeIf { it >= 0L }
            } else {
                null
            }
            return name to size
        }
        return fallbackName to null
    }

    private fun copyUriBounded(uri: Uri, target: File, displayName: String) {
        val resolver = ProcessContext.application.contentResolver
        val input = resolver.openInputStream(uri)
            ?: throw IOException("Unable to open selected document '$displayName'")
        val buffer = ByteArray(COPY_BUFFER_BYTES)
        var total = 0L
        input.use { src ->
            FileOutputStream(target).use { dst ->
                while (true) {
                    val read = src.read(buffer)
                    if (read < 0) break
                    total += read
                    if (total > VulkanDriverCatalog.MAX_IMPORT_BYTES) {
                        throw IllegalArgumentException(
                            "Selected driver file '$displayName' exceeds " +
                                "${VulkanDriverCatalog.MAX_IMPORT_BYTES} bytes",
                        )
                    }
                    dst.write(buffer, 0, read)
                }
            }
        }
    }

    private suspend fun queryDisplayByEmployeeName(name: String): DisplayState? = try {
        val endpoint = supervisor.find(name)?.endpoint ?: return null
        GraphicsControlBinder.asClient(endpoint).state()
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: Throwable) {
        null
    }

    private inline fun <T> mapDriverErrors(block: () -> T): T = try {
        block()
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (error: IllegalArgumentException) {
        throw StatusException(
            Status.INVALID_ARGUMENT
                .withDescription(error.message ?: "Invalid Vulkan driver request")
                .withCause(error),
        )
    } catch (error: IOException) {
        throw StatusException(
            Status.INVALID_ARGUMENT
                .withDescription(error.message ?: "Failed to read Vulkan driver file")
                .withCause(error),
        )
    } catch (error: SecurityException) {
        throw StatusException(
            Status.INVALID_ARGUMENT
                .withDescription(error.message ?: "Permission denied reading Vulkan driver file")
                .withCause(error),
        )
    }

    private fun VulkanDriverStore.DriverCatalogState.toProto(): VulkanDriverCatalogProto =
        VulkanDriverCatalogProto.newBuilder()
            .setDefaultDriverId(defaultDriverId)
            .setDeviceSoc(deviceSoc)
            .setDeviceApiLevel(deviceApiLevel)
            .addAllDrivers(drivers.map { it.toProto() })
            .build()

    private fun VulkanDriverStore.DriverOption.toProto(): VulkanDriverOption =
        VulkanDriverOption.newBuilder()
            .setId(id)
            .setKind(kind.toProto())
            .setName(name)
            .setVersion(version)
            .setVendor(vendor)
            .setLicense(license)
            .setDescription(description)
            .setLibraryName(libraryName)
            .setSizeBytes(sizeBytes)
            .setInstalled(installed)
            .setRecommended(recommended)
            .setPageAligned16K(pageAligned16K)
            .setMinApi(minApi)
            .setSplitName(splitName)
            .build()

    private fun VulkanDriverCatalog.Kind.toProto(): VulkanDriverKind = when (this) {
        VulkanDriverCatalog.Kind.SYSTEM -> VulkanDriverKind.VULKAN_DRIVER_KIND_SYSTEM
        VulkanDriverCatalog.Kind.BUILTIN -> VulkanDriverKind.VULKAN_DRIVER_KIND_BUILTIN
        VulkanDriverCatalog.Kind.CUSTOM -> VulkanDriverKind.VULKAN_DRIVER_KIND_CUSTOM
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

    private companion object {
        const val COPY_BUFFER_BYTES = 64 * 1024
    }
}

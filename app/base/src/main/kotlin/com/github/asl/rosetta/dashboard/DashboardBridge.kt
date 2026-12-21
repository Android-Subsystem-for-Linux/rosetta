package com.github.asl.rosetta.dashboard

import android.content.Context
import android.graphics.RectF
import android.util.Log
import androidx.compose.ui.unit.IntSize
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.github.asl.dashboard.proto.ConfigPayload
import com.github.asl.dashboard.proto.DashboardHostServiceGrpcKt
import com.github.asl.dashboard.proto.DashboardServiceGrpcKt
import com.github.asl.dashboard.proto.DownloadRequest
import com.github.asl.dashboard.proto.EngineStatus
import com.github.asl.dashboard.proto.FirstPageKind
import com.github.asl.dashboard.proto.FirstPageReport
import com.github.asl.dashboard.proto.FrameMeasurement
import com.github.asl.dashboard.proto.HostCommand
import com.github.asl.dashboard.proto.OpenDisplayRequest
import com.github.asl.dashboard.proto.OverlayState
import com.github.asl.dashboard.proto.ProbeRegistryRequest
import com.github.asl.dashboard.proto.ProbeRegistryResponse
import com.github.asl.dashboard.proto.SchemeState
import com.github.asl.dashboard.proto.ViewportUpdate
import com.github.asl.grpcjsb.GrpcJsbServer
import com.github.asl.grpcjsb.SplitGrpcJsbHandlerRegistry
import com.github.asl.rosetta.arcane.ArcaneBootstrap
import com.github.asl.sys.core.FeatureNotInstalledException
import com.github.asl.sys.engine.EngineControl
import com.google.protobuf.Empty
import io.grpc.Attributes
import io.grpc.Status
import io.grpc.StatusException
import java.io.IOException
import java.util.concurrent.CopyOnWriteArraySet
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Serves one dashboard session over `framework/grpcjsb`: exposes `DashboardService` (Arcane UI)
 * and `DashboardHostService` (injected shell bridge), plus dynamically discovered Split APK
 * gRPC services via [SplitGrpcJsbHandlerRegistry].
 */
class DashboardBridge(
    applicationContext: Context,
    session: ArcaneBootstrap.Session,
    private val viewportSize: () -> IntSize,
    private val postVisualState: (() -> Unit) -> Unit,
    private val viewport: () -> ViewportUpdate,
    private val onScheme: (dark: Boolean, oled: Boolean) -> Unit,
    private val onOverlay: (open: Boolean) -> Unit,
    private val onDownload: (name: String, data: ByteArray) -> Unit,
    private val onOpenDisplay: (
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) -> Unit,
    private val onOpenPermissions: () -> Unit,
) : AutoCloseable {
    /** The first interactive page, in the pixels of a [viewWidth] x [viewHeight] WebView. */
    data class Frame(
        val viewWidth: Int,
        val viewHeight: Int,
        val containers: Boolean,
        val compact: Boolean,
        val title: String?,
        val titleTop: Float?,
        val nav: RectF?,
        val navRadius: Float,
        val dark: Boolean,
        val oled: Boolean = false,
        val reduceMotion: Boolean,
    )

    private sealed interface FirstPagePhase {
        data object AwaitingReport : FirstPagePhase

        data class PendingMeasure(val containers: Boolean) : FirstPagePhase

        data class Measuring(val containers: Boolean) : FirstPagePhase

        data object Completed : FirstPagePhase
    }

    private val engine: EngineControl = session.engine
    private val docker = session.docker
    private val frame = CompletableDeferred<Frame>()
    private val commandWatchers = CopyOnWriteArraySet<Channel<HostCommand>>()
    private var firstPagePhase: FirstPagePhase = FirstPagePhase.AwaitingReport

    val server: GrpcJsbServer = GrpcJsbServer.builder()
        .addService(DashboardServiceImpl())
        .addService(DashboardHostServiceImpl())
        .fallbackHandlerRegistry(
            SplitGrpcJsbHandlerRegistry(
                context = applicationContext,
                attributes = Attributes.newBuilder()
                    .set(DashboardGrpcAttributes.BOSS, session.boss)
                    .build(),
            ),
        )
        .build()

    init {
        server.start()
    }

    /**
     * Waits for the page's first painted frame. Only started foreground time counts against
     * [FIRST_FRAME_TIMEOUT], and cancelling a caller does not cancel the shared [frame], so a
     * recreated activity keeps waiting on the same load.
     */
    suspend fun firstFrame(lifecycle: Lifecycle): Frame = coroutineScope {
        val deadline = launch {
            lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
                delay(FIRST_FRAME_TIMEOUT)
                fail(IOException("The dashboard did not paint within $FIRST_FRAME_TIMEOUT"))
            }
        }
        try {
            frame.await()
        } finally {
            deadline.cancel()
        }
    }

    /** Retries the first-frame measurement once the WebView has been laid out with a size. */
    fun onViewportReady() {
        val pending = firstPagePhase as? FirstPagePhase.PendingMeasure ?: return
        if (!frame.isCompleted && viewportSize().width > 0 && commandWatchers.isNotEmpty()) {
            firstPagePhase = FirstPagePhase.Measuring(pending.containers)
            broadcast(HostCommand.newBuilder().setMeasure(Empty.getDefaultInstance()).build())
        }
    }

    /** Fails the wait for the first frame; false once the page has been handed over. */
    fun fail(error: Exception): Boolean {
        val completed = frame.completeExceptionally(error)
        if (completed) firstPagePhase = FirstPagePhase.Completed
        return completed
    }

    override fun close() {
        firstPagePhase = FirstPagePhase.Completed
        frame.cancel()
        for (watcher in commandWatchers.toList()) {
            watcher.close()
        }
        commandWatchers.clear()
        server.shutdownNow()
    }

    fun sendViewport(update: ViewportUpdate) =
        broadcast(HostCommand.newBuilder().setViewport(update).build())

    fun focusTitle() =
        broadcast(HostCommand.newBuilder().setFocusTitle(Empty.getDefaultInstance()).build())

    fun dismissOverlay() =
        broadcast(HostCommand.newBuilder().setDismissOverlay(Empty.getDefaultInstance()).build())

    private fun broadcast(command: HostCommand) {
        for (watcher in commandWatchers) {
            watcher.trySend(command)
        }
    }

    private fun reportFirstPage(report: FirstPageReport) {
        if (frame.isCompleted) return
        when (report.kind) {
            FirstPageKind.FIRST_PAGE_KIND_CONTAINERS,
            FirstPageKind.FIRST_PAGE_KIND_PROMPT,
            -> {
                firstPagePhase = FirstPagePhase.PendingMeasure(
                    containers = report.kind == FirstPageKind.FIRST_PAGE_KIND_CONTAINERS,
                )
                onViewportReady()
            }

            FirstPageKind.FIRST_PAGE_KIND_ERROR -> fail(
                IOException(report.detail.ifBlank { "Missing first-page error detail" }),
            )

            else -> fail(IOException("Unknown first-page kind: ${report.kind}"))
        }
    }

    /** The hand-off waits until the WebView's next draw shows the measured page. */
    private fun measured(content: FrameMeasurement) {
        val containers = when (val phase = firstPagePhase) {
            is FirstPagePhase.PendingMeasure -> phase.containers

            is FirstPagePhase.Measuring -> phase.containers

            FirstPagePhase.AwaitingReport,
            FirstPagePhase.Completed,
            -> return
        }
        val size = viewportSize()
        if (size.width <= 0 || content.width <= 0f) {
            firstPagePhase = FirstPagePhase.PendingMeasure(containers)
            return
        }
        val scale = size.width / content.width
        val title = if (content.hasTitle()) content.title else null
        val nav = if (content.hasNav()) content.nav else null
        val measuredFrame = Frame(
            viewWidth = size.width,
            viewHeight = size.height,
            containers = containers,
            compact = content.windowClass == "compact",
            title = title?.text,
            titleTop = if (title != null && title.hasBox()) title.box.top * scale else null,
            nav = if (nav != null && nav.hasBox()) {
                RectF(
                    nav.box.left * scale,
                    nav.box.top * scale,
                    nav.box.right * scale,
                    nav.box.bottom * scale,
                )
            } else {
                null
            },
            navRadius = (nav?.radius ?: 0f) * scale,
            dark = content.dark,
            oled = content.oled,
            reduceMotion = content.reduceMotion,
        )
        postVisualState {
            firstPagePhase = FirstPagePhase.Completed
            frame.complete(measuredFrame)
        }
    }

    private inner class DashboardServiceImpl :
        DashboardServiceGrpcKt.DashboardServiceCoroutineImplBase(Dispatchers.IO) {
        override suspend fun getStatus(request: Empty): EngineStatus = buildStatus()

        override suspend fun readConfig(request: Empty): ConfigPayload =
            ConfigPayload.newBuilder().setConfigJson(engine.readConfig()).build()

        override suspend fun updateConfig(request: ConfigPayload): Empty {
            engine.updateConfig(request.configJson)
            return Empty.getDefaultInstance()
        }

        override suspend fun probeRegistry(request: ProbeRegistryRequest): ProbeRegistryResponse =
            ProbeRegistryResponse.newBuilder()
                .setResultJson(engine.probeRegistry(request.target))
                .build()

        override suspend fun openDisplay(request: OpenDisplayRequest): Empty {
            if (request.containerId.isBlank()) {
                throw StatusException(Status.INVALID_ARGUMENT.withDescription("Empty containerId"))
            }
            val containerName = request.containerName.ifBlank { request.containerId.take(12) }
            try {
                withContext(Dispatchers.Main) {
                    onOpenDisplay(request.containerId, containerName, request.dark, request.oled)
                }
            } catch (missing: FeatureNotInstalledException) {
                throw StatusException(
                    Status.FAILED_PRECONDITION
                        .withDescription(missing.message ?: "Display feature is not installed")
                        .withCause(missing),
                )
            }
            return Empty.getDefaultInstance()
        }

        override suspend fun openPermissions(request: Empty): Empty {
            withContext(Dispatchers.Main) { onOpenPermissions() }
            return Empty.getDefaultInstance()
        }

        override suspend fun reportFirstPage(request: FirstPageReport): Empty {
            withContext(Dispatchers.Main.immediate) {
                this@DashboardBridge.reportFirstPage(request)
            }
            return Empty.getDefaultInstance()
        }
    }

    private inner class DashboardHostServiceImpl :
        DashboardHostServiceGrpcKt.DashboardHostServiceCoroutineImplBase(Dispatchers.IO) {
        override fun watchCommands(request: Empty): Flow<HostCommand> = flow {
            val watcher = Channel<HostCommand>(capacity = Channel.UNLIMITED)
            withContext(Dispatchers.Main.immediate) {
                commandWatchers.add(watcher)
                watcher.trySend(HostCommand.newBuilder().setViewport(viewport()).build())
                onViewportReady()
            }
            try {
                for (command in watcher) {
                    emit(command)
                }
            } finally {
                commandWatchers.remove(watcher)
                watcher.close()
            }
        }

        override suspend fun reportFrame(request: FrameMeasurement): Empty {
            withContext(Dispatchers.Main.immediate) { measured(request) }
            return Empty.getDefaultInstance()
        }

        override suspend fun reportScheme(request: SchemeState): Empty {
            withContext(Dispatchers.Main.immediate) { onScheme(request.dark, request.oled) }
            return Empty.getDefaultInstance()
        }

        override suspend fun reportOverlay(request: OverlayState): Empty {
            withContext(Dispatchers.Main.immediate) { onOverlay(request.open) }
            return Empty.getDefaultInstance()
        }

        override suspend fun saveDownload(request: DownloadRequest): Empty {
            withContext(Dispatchers.Main.immediate) {
                onDownload(request.name, request.data.toByteArray())
            }
            return Empty.getDefaultInstance()
        }
    }

    @Serializable
    private data class DockerInfo(
        @SerialName("OperatingSystem") val operatingSystem: String = "Android",
        @SerialName("Architecture") val architecture: String = "aarch64",
        @SerialName("ContainersRunning") val containersRunning: Int = 0,
        @SerialName("ContainersPaused") val containersPaused: Int = 0,
        @SerialName("ContainersStopped") val containersStopped: Int = 0,
        @SerialName("Images") val images: Int = 0,
    )

    @Serializable
    private data class DockerVersion(
        @SerialName("Version") val version: String = "",
        @SerialName("ApiVersion") val apiVersion: String = "",
    )

    private suspend fun buildStatus(): EngineStatus {
        val socketPath = engine.socketPath()
        val info = decodeOrNull<DockerInfo>("/info")
        val version = decodeOrNull<DockerVersion>("/version")
        return EngineStatus.newBuilder()
            .setRunning(info != null)
            .setSocketPath(socketPath)
            .setDockerVersion(version?.version.orEmpty())
            .setApiVersion(version?.apiVersion.orEmpty())
            .setOs(info?.operatingSystem ?: "Android")
            .setArch(info?.architecture ?: "aarch64")
            .setContainersRunning(info?.containersRunning ?: 0)
            .setContainersPaused(info?.containersPaused ?: 0)
            .setContainersStopped(info?.containersStopped ?: 0)
            .setImages(info?.images ?: 0)
            .build()
    }

    /** An unreachable daemon is a status, not an error: the page shows the engine as stopped. */
    private inline fun <reified T> decodeOrNull(path: String): T? = try {
        docker.get(path).takeIf { it.code == 200 }?.let { JSON.decodeFromString<T>(it.body) }
    } catch (error: IOException) {
        if (Log.isLoggable(TAG, Log.INFO)) Log.i(TAG, "Docker $path unavailable", error)
        null
    }

    private companion object {
        const val TAG = "DashboardBridge"
        val JSON = Json { ignoreUnknownKeys = true }
        val FIRST_FRAME_TIMEOUT = 45.seconds
    }
}

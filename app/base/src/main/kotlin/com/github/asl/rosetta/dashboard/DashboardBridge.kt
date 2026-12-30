package com.github.asl.rosetta.dashboard

import android.graphics.RectF
import android.net.Uri
import androidx.compose.ui.unit.IntSize
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.github.asl.dashboard.proto.AppPackageInfo
import com.github.asl.dashboard.proto.ClipboardText
import com.github.asl.dashboard.proto.ConfigPayload
import com.github.asl.dashboard.proto.DashboardHostServiceGrpcKt
import com.github.asl.dashboard.proto.DashboardServiceGrpcKt
import com.github.asl.dashboard.proto.DownloadRequest
import com.github.asl.dashboard.proto.EngineStatus
import com.github.asl.dashboard.proto.ExternalUrlRequest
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
import com.github.asl.foundation.split.FeatureNotInstalledException
import com.github.asl.grpcjsb.GrpcJsbServer
import com.github.asl.grpcjsb.SplitHandlerRegistry
import com.github.asl.rosetta.webui.WebUiControl
import com.github.asl.sys.engine.EngineControl
import com.google.protobuf.Empty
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
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Serves one dashboard session over `framework/grpcjsb`: exposes `DashboardService` (WebUI)
 * and `DashboardHostService` (embedded shell bridge), plus dynamically discovered Split APK
 * gRPC services via [SplitHandlerRegistry].
 */
class DashboardBridge(
    session: DashboardHost.Session,
    private val viewportSize: () -> IntSize,
    private val postVisualState: (() -> Unit) -> Unit,
    private val viewport: () -> ViewportUpdate,
    private val onScheme: (dark: Boolean, oled: Boolean) -> Unit,
    private val onOverlay: (open: Boolean) -> Unit,
    private val onDownload: (name: String, data: ByteArray) -> Unit,
    private val onPickDocument: suspend (mimeTypes: Array<String>) -> Uri?,
    private val onRefreshLocalSession: suspend () -> Unit,
    private val onReadClipboard: () -> String,
    private val onWriteClipboard: (text: String) -> Unit,
    private val onOpenExternalUrl: (url: String) -> Unit,
    private val onOpenDisplay: (
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) -> Unit,
    private val onOpenPermissions: () -> Unit,
    discoverSplitServices: Boolean = true,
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
    private val webUi: WebUiControl = session.webUi
    private val frame = CompletableDeferred<Frame>()
    private val commandWatchers = CopyOnWriteArraySet<Channel<HostCommand>>()
    private var firstPagePhase: FirstPagePhase = FirstPagePhase.AwaitingReport

    val server: GrpcJsbServer = GrpcJsbServer.builder()
        .addService(DashboardServiceImpl())
        .addService(DashboardHostServiceImpl())
        .apply {
            if (discoverSplitServices) {
                fallbackHandlerRegistry(
                    SplitHandlerRegistry.discover(
                        service = DashboardServiceContributor::class.java,
                    ) { contributor ->
                        contributor.createServices(
                            DashboardServiceContributor.HostContext(
                                supervisor = session.supervisor,
                                pickDocument = onPickDocument,
                            ),
                        )
                    },
                )
            }
        }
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

    internal fun completeFirstFrame(measured: Frame): Boolean {
        firstPagePhase = FirstPagePhase.Completed
        return frame.complete(measured)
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
            completeFirstFrame(measuredFrame)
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
                        .withDescription(missing.message ?: "Graphics feature is not installed")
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

        override suspend fun getAppPackageInfo(request: Empty): AppPackageInfo =
            InstalledSplitsInspector.inspect()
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

        override suspend fun refreshLocalSession(request: Empty): Empty {
            onRefreshLocalSession()
            return Empty.getDefaultInstance()
        }

        override suspend fun readClipboard(request: Empty): ClipboardText {
            val text = withContext(Dispatchers.Main.immediate) { onReadClipboard() }
            return ClipboardText.newBuilder().setText(text).build()
        }

        override suspend fun writeClipboard(request: ClipboardText): Empty {
            withContext(Dispatchers.Main.immediate) { onWriteClipboard(request.text) }
            return Empty.getDefaultInstance()
        }

        override suspend fun openExternalUrl(request: ExternalUrlRequest): Empty {
            val url = DashboardShellActions.parseAllowedExternalUrl(request.url)
                ?: throw StatusException(
                    Status.INVALID_ARGUMENT.withDescription(
                        "Only http and https URLs are supported",
                    ),
                )
            withContext(Dispatchers.Main.immediate) { onOpenExternalUrl(url) }
            return Empty.getDefaultInstance()
        }
    }

    @Serializable
    private data class EngineStatusPayload(
        val running: Boolean = false,
        val socketPath: String = "",
        val dockerVersion: String = "",
        val apiVersion: String = "",
        val os: String = "Android",
        val arch: String = "aarch64",
        val containersRunning: Int = 0,
        val containersPaused: Int = 0,
        val containersStopped: Int = 0,
        val images: Int = 0,
    )

    private suspend fun buildStatus(): EngineStatus {
        val raw = webUi.getEngineStatus()
        val payload = JSON.decodeFromString<EngineStatusPayload>(raw)
        val socketPath = payload.socketPath.ifBlank { engine.socketPath() }
        return EngineStatus.newBuilder()
            .setRunning(payload.running)
            .setSocketPath(socketPath)
            .setDockerVersion(payload.dockerVersion)
            .setApiVersion(payload.apiVersion)
            .setOs(payload.os)
            .setArch(payload.arch)
            .setContainersRunning(payload.containersRunning)
            .setContainersPaused(payload.containersPaused)
            .setContainersStopped(payload.containersStopped)
            .setImages(payload.images)
            .build()
    }

    private companion object {
        val JSON = Json { ignoreUnknownKeys = true }
        val FIRST_FRAME_TIMEOUT = 45.seconds
    }
}

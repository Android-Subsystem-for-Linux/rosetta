package com.github.asl.rosetta.dashboard

import android.graphics.RectF
import android.util.Base64
import android.util.Log
import android.webkit.WebView
import androidx.compose.ui.unit.IntSize
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.github.asl.parcel.display.DisplayState
import com.github.asl.process.Boss
import com.github.asl.rosetta.arcane.ArcaneBootstrap
import com.github.asl.sys.display.DisplayControlBinder
import com.github.asl.sys.display.DisplaySockets
import com.github.asl.sys.display.DisplayTrade
import com.github.asl.sys.engine.EngineControl
import java.io.IOException
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * Serves one dashboard session over the WebView bridge channel: the page's `window.rosettaBridge`
 * requests go to [EngineControl] and [Boss], while the host sends viewport and layout commands.
 */
class DashboardBridge(
    parentScope: CoroutineScope,
    session: ArcaneBootstrap.Session,
    private val viewportSize: () -> IntSize,
    private val viewport: () -> JsonObject,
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
    /** Delivers a JSON message string back to the page (WebMessageListener or JS bridge). */
    fun interface HostChannel {
        fun postMessage(message: String)
    }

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

    @Serializable
    private class Title(val text: String, val box: List<Float>)

    @Serializable
    private class Nav(val box: List<Float>, val radius: Float)

    @Serializable
    private class Measurement(
        val width: Float,
        val windowClass: String,
        val title: Title?,
        val nav: Nav?,
        val dark: Boolean,
        val oled: Boolean = false,
        val reduceMotion: Boolean,
    )

    @Serializable
    private class Scheme(val dark: Boolean, val oled: Boolean = false)

    @Serializable
    private class OverlayState(val open: Boolean = false)

    @Serializable
    private class Download(val name: String, val data: String)

    private sealed interface FirstPagePhase {
        data object AwaitingReport : FirstPagePhase

        data class PendingMeasure(val containers: Boolean) : FirstPagePhase

        data class Measuring(val containers: Boolean) : FirstPagePhase

        data object Completed : FirstPagePhase
    }

    private val job = SupervisorJob(parentScope.coroutineContext[Job])
    private val scope = CoroutineScope(parentScope.coroutineContext + job)
    private val boss: Boss = session.boss
    private val engine: EngineControl = session.engine
    private val docker = session.docker
    private val frame = CompletableDeferred<Frame>()
    private var host: HostChannel? = null
    private var firstPagePhase: FirstPagePhase = FirstPagePhase.AwaitingReport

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
        if (!frame.isCompleted && viewportSize().width > 0 && host != null) {
            firstPagePhase = FirstPagePhase.Measuring(pending.containers)
            post(buildJsonObject { put("type", "measure") })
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
        job.cancel()
        host = null
    }

    fun post(message: JsonObject) {
        host?.postMessage(message.toString())
    }

    fun focusTitle() = post(buildJsonObject { put("type", "focusTitle") })

    fun dismissOverlay() = post(buildJsonObject { put("type", "dismissOverlay") })

    fun onMessage(view: WebView, raw: String, channel: HostChannel) {
        // SerializationException and JSON accessor errors are IllegalArgumentExceptions.
        try {
            val content = JSON.parseToJsonElement(raw).jsonObject
            when (val type = (content["type"] as? JsonPrimitive)?.content) {
                null -> receive(content, raw, channel)

                "connect" -> {
                    host = channel
                    post(viewport())
                    onViewportReady()
                }

                "frame" -> measured(view, JSON.decodeFromJsonElement(content))

                "scheme" -> JSON.decodeFromJsonElement<Scheme>(content).let {
                    onScheme(it.dark, it.oled)
                }

                "overlay" -> JSON.decodeFromJsonElement<OverlayState>(content).let {
                    onOverlay(it.open)
                }

                "download" -> JSON.decodeFromJsonElement<Download>(content).let {
                    onDownload(it.name, Base64.decode(it.data, Base64.DEFAULT))
                }

                else -> Log.w(TAG, "Unknown bridge message type: $type")
            }
        } catch (error: IllegalArgumentException) {
            Log.w(TAG, "Malformed bridge message: ${raw.take(MAX_LOGGED)}", error)
        }
    }

    private fun receive(request: JsonObject, raw: String, channel: HostChannel) {
        val method = (request["method"] as? JsonPrimitive)?.content
        val params = request["params"] as? JsonObject
        if (method == "firstPage") {
            reportFirstPage(params ?: JsonObject(emptyMap()))
            return
        }
        val id = (request["id"] as? JsonPrimitive)?.content
        if (method == null || id == null) {
            Log.w(TAG, "Bridge request without method or id: ${raw.take(MAX_LOGGED)}")
            return
        }
        scope.launch(Dispatchers.IO) {
            val response = try {
                buildJsonObject {
                    put("id", id)
                    put("ok", true)
                    put("result", dispatch(method, params))
                }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                buildJsonObject {
                    put("id", id)
                    put("ok", false)
                    put("error", error.message ?: error.javaClass.simpleName)
                }
            }
            // A reply to a replaced document matches none of its pending requests.
            withContext(Dispatchers.Main) { channel.postMessage(response.toString()) }
        }
    }

    private fun reportFirstPage(params: JsonObject) {
        if (frame.isCompleted) return
        when (val kind = (params["kind"] as? JsonPrimitive)?.content) {
            "containers", "prompt" -> {
                firstPagePhase = FirstPagePhase.PendingMeasure(containers = kind == "containers")
                onViewportReady()
            }

            "error" -> fail(
                IOException(
                    (params["detail"] as? JsonPrimitive)?.content
                        ?: "Missing first-page error detail",
                ),
            )

            else -> fail(IOException("Unknown first-page kind: $kind"))
        }
    }

    /** The hand-off waits until the WebView's next draw shows the measured page. */
    private fun measured(view: WebView, content: Measurement) {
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
        val measuredFrame = Frame(
            viewWidth = size.width,
            viewHeight = size.height,
            containers = containers,
            compact = content.windowClass == "compact",
            title = content.title?.text,
            titleTop = content.title?.box?.getOrNull(1)?.times(scale),
            nav = content.nav?.box?.takeIf { it.size >= 4 }?.let {
                RectF(it[0] * scale, it[1] * scale, it[2] * scale, it[3] * scale)
            },
            navRadius = (content.nav?.radius ?: 0f) * scale,
            dark = content.dark,
            oled = content.oled,
            reduceMotion = content.reduceMotion,
        )
        view.postVisualStateCallback(
            0,
            object : WebView.VisualStateCallback() {
                override fun onComplete(requestId: Long) {
                    firstPagePhase = FirstPagePhase.Completed
                    frame.complete(measuredFrame)
                }
            },
        )
    }

    private suspend fun dispatch(method: String, params: JsonObject?): JsonElement = when (method) {
        "getStatus" -> buildStatus()

        "readConfig" -> {
            val config = engine.readConfig()
            JsonPrimitive(config)
        }

        "updateConfig" -> {
            val configJson = params?.get("configJson")?.jsonPrimitive?.content
                ?: error("Missing configJson")
            engine.updateConfig(configJson)
            buildJsonObject { put("ok", true) }
        }

        "probeRegistry" -> {
            val target = params?.get("target")?.jsonPrimitive?.content.orEmpty()
            val result = engine.probeRegistry(target)
            JsonPrimitive(result)
        }

        "openDisplay" -> {
            val containerId = params?.get("containerId")?.jsonPrimitive?.content
                ?: error("Missing containerId")
            require(containerId.isNotBlank()) { "Empty containerId" }
            val containerName = params["containerName"]?.jsonPrimitive?.content
                ?: containerId.take(12)
            val dark = params["dark"]?.jsonPrimitive?.booleanOrNull ?: true
            val oled = params["oled"]?.jsonPrimitive?.booleanOrNull ?: false
            withContext(Dispatchers.Main) {
                onOpenDisplay(containerId, containerName, dark, oled)
            }
            buildJsonObject { put("ok", true) }
        }

        "getDisplayState" -> {
            val containerId = params?.get("containerId")?.jsonPrimitive?.content
                ?: error("Missing containerId")
            queryDisplayState(containerId) ?: JsonNull
        }

        "listDisplays" -> listDisplayStates()

        "openPermissions" -> {
            withContext(Dispatchers.Main) {
                onOpenPermissions()
            }
            buildJsonObject { put("ok", true) }
        }

        else -> error("Unknown bridge method: $method")
    }

    private suspend fun queryDisplayState(containerId: String): JsonObject? {
        for (name in DisplaySockets.employeeNameCandidates(containerId)) {
            val state = queryDisplayByEmployeeName(name) ?: continue
            return displayStateJson(containerId, state)
        }
        return null
    }

    private suspend fun listDisplayStates(): JsonElement = buildJsonArray {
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
            val state = queryDisplayByEmployeeName(name) ?: continue
            val containerId = DisplaySockets.containerIdFromEmployeeName(name)
            add(displayStateJson(containerId, state))
        }
    }

    private suspend fun queryDisplayByEmployeeName(name: String): DisplayState? = try {
        val endpoint = boss.find(name)?.endpoint ?: return null
        DisplayControlBinder.asClient(endpoint).state()
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: Throwable) {
        null
    }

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

    @Serializable
    private data class BridgeStatus(
        val running: Boolean,
        val socketPath: String,
        val dockerVersion: String,
        val apiVersion: String,
        val os: String,
        val arch: String,
        val containersRunning: Int,
        val containersPaused: Int,
        val containersStopped: Int,
        val images: Int,
    )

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

    private suspend fun buildStatus(): JsonObject {
        val socketPath = engine.socketPath()
        val info = decodeOrNull<DockerInfo>("/info")
        val version = decodeOrNull<DockerVersion>("/version")
        return JSON.encodeToJsonElement(
            BridgeStatus(
                running = info != null,
                socketPath = socketPath,
                dockerVersion = version?.version.orEmpty(),
                apiVersion = version?.apiVersion.orEmpty(),
                os = info?.operatingSystem ?: "Android",
                arch = info?.architecture ?: "aarch64",
                containersRunning = info?.containersRunning ?: 0,
                containersPaused = info?.containersPaused ?: 0,
                containersStopped = info?.containersStopped ?: 0,
                images = info?.images ?: 0,
            ),
        ).jsonObject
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
        const val MAX_LOGGED = 256
        val JSON = Json {
            ignoreUnknownKeys = true
            encodeDefaults = true
        }
        val FIRST_FRAME_TIMEOUT = 45.seconds
    }
}

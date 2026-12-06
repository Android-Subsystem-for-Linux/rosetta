package com.github.rosetta.app

import android.graphics.RectF
import android.util.Log
import androidx.compose.ui.unit.IntSize
import androidx.core.net.toUri
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.github.rosetta.sys.core.IEngine
import com.github.rosetta.sys.display.DisplayRole
import com.github.rosetta.sys.display.DisplayState
import com.github.rosetta.sys.display.IDisplay
import com.github.rosetta.worker.ISupervisor
import java.io.IOException
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.json.JSONArray
import org.json.JSONObject
import org.mozilla.geckoview.WebExtension

/**
 * Serves one dashboard session over the bridge extension's native port: the page's
 * window.rosettaBridge requests go to [IEngine], and the host sends viewport and layout commands.
 */
class DashboardBridge(
    private val scope: CoroutineScope,
    session: ArcaneBootstrap.Session,
    private val viewportSize: () -> IntSize,
    private val viewport: () -> JSONObject,
    private val onScheme: (dark: Boolean) -> Unit,
    private val onOpenDisplay: (
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) -> Unit,
) : WebExtension.MessageDelegate,
    WebExtension.PortDelegate {
    /** The first interactive page, in the pixels of a [viewWidth] x [viewHeight] GeckoView. */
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
        val reduceMotion: Boolean,
    )

    private val supervisor: ISupervisor = session.supervisor
    private val engine: IEngine = session.engine
    private val docker = session.docker
    private val origin = session.origin.toUri()
    private val frame = CompletableDeferred<Frame>()
    private var port: WebExtension.Port? = null
    private var reported: Boolean? = null
    private var measurePending = false

    /**
     * Waits for the page's first painted frame. A stopped activity has no surface and Gecko runs
     * no frame callbacks for it, so only started time counts: each return to the foreground gives
     * the page the whole [FIRST_FRAME_TIMEOUT] again. Cancelling a caller does not cancel the
     * shared [frame], so a recreated activity can keep waiting on the same load.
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

    /** Retries the first-frame measurement once a [GeckoView] has been laid out with a size. */
    fun onViewportReady() {
        if (measurePending && !frame.isCompleted && viewportSize().width > 0 && port != null) {
            measurePending = false
            post(JSONObject().put("type", "measure"))
        }
    }

    /** Fails the wait for the first frame; false once the page has been handed over. */
    fun fail(error: Exception): Boolean = frame.completeExceptionally(error)

    fun post(message: JSONObject) {
        port?.postMessage(message)
    }

    fun focusTitle() = post(JSONObject().put("type", "focusTitle"))

    override fun onConnect(port: WebExtension.Port) {
        val sender = port.sender.url.toUri()
        if (sender.scheme != origin.scheme || sender.host != origin.host ||
            sender.port != origin.port
        ) {
            Log.w(TAG, "Rejected bridge port from ${port.sender.url}")
            port.disconnect()
            return
        }
        port.setDelegate(this)
        this.port = port
        port.postMessage(viewport())
        onViewportReady()
    }

    override fun onDisconnect(port: WebExtension.Port) {
        if (this.port === port) this.port = null
    }

    override fun onPortMessage(message: Any, port: WebExtension.Port) {
        val content = message as JSONObject
        when (val type = content.getString("type")) {
            "page" -> receive(content.getString("data"), port)
            "frame" -> measured(content)
            "scheme" -> onScheme(content.getBoolean("dark"))
            else -> Log.w(TAG, "Unknown bridge message type: $type")
        }
    }

    private fun receive(raw: String, port: WebExtension.Port) {
        val request = try {
            JSON.parseToJsonElement(raw).jsonObject
        } catch (error: SerializationException) {
            Log.w(TAG, "Malformed bridge request: $raw", error)
            return
        } catch (error: IllegalArgumentException) {
            Log.w(TAG, "Bridge request is not an object: $raw", error)
            return
        }
        val method = (request["method"] as? JsonPrimitive)?.content
        val params = request["params"] as? JsonObject
        if (method == "firstPage") {
            reportFirstPage(params ?: JsonObject(emptyMap()))
            return
        }
        val id = (request["id"] as? JsonPrimitive)?.content
        if (method == null || id == null) {
            Log.w(TAG, "Bridge request without method or id: $raw")
            return
        }
        scope.launch(Dispatchers.IO) {
            val response = try {
                buildJsonObject {
                    put("id", id)
                    put("ok", true)
                    put("result", dispatch(method, params))
                }
            } catch (error: Exception) {
                buildJsonObject {
                    put("id", id)
                    put("ok", false)
                    put("error", error.message ?: error.javaClass.simpleName)
                }
            }
            withContext(Dispatchers.Main) {
                // A reload replaces the port; its replies are dropped with the old document.
                if (this@DashboardBridge.port === port) {
                    port.postMessage(
                        JSONObject().put("type", "reply").put("data", response.toString()),
                    )
                }
            }
        }
    }

    private fun reportFirstPage(params: JsonObject) {
        if (frame.isCompleted) return
        when (val kind = (params["kind"] as? JsonPrimitive)?.content) {
            "containers", "prompt" -> {
                reported = kind == "containers"
                if (viewportSize().width > 0 && port != null) {
                    measurePending = false
                    post(JSONObject().put("type", "measure"))
                } else {
                    measurePending = true
                }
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

    private fun measured(content: JSONObject) {
        val containers = reported ?: return
        val size = viewportSize()
        val cssWidth = content.getDouble("width").toFloat()
        if (size.width <= 0 || cssWidth <= 0f) {
            measurePending = true
            return
        }
        val scale = size.width / cssWidth
        val title = content.optJSONObject("title")
        val nav = content.optJSONObject("nav")
        val measured = Frame(
            viewWidth = size.width,
            viewHeight = size.height,
            containers = containers,
            compact = content.getString("windowClass") == "compact",
            title = title?.getString("text"),
            titleTop = title?.getJSONArray("box")?.getDouble(1)?.toFloat()?.times(scale),
            nav = nav?.getJSONArray("box")?.let { box(it, scale) },
            navRadius = (nav?.getDouble("radius")?.toFloat() ?: 0f) * scale,
            dark = content.getBoolean("dark"),
            reduceMotion = content.getBoolean("reduceMotion"),
        )
        frame.complete(measured)
    }

    private fun box(values: JSONArray, scale: Float) = RectF(
        values.getDouble(0).toFloat() * scale,
        values.getDouble(1).toFloat() * scale,
        values.getDouble(2).toFloat() * scale,
        values.getDouble(3).toFloat() * scale,
    )

    private suspend fun dispatch(method: String, params: JsonObject?): JsonElement = when (method) {
        "getStatus" -> buildStatus()

        "readConfig" -> JsonPrimitive(engine.readConfig())

        "updateConfig" -> {
            val configJson = params?.get("configJson")?.jsonPrimitive?.content
                ?: error("Missing configJson")
            engine.updateConfig(configJson)
            buildJsonObject { put("ok", true) }
        }

        "probeRegistry" -> {
            val target = params?.get("target")?.jsonPrimitive?.content.orEmpty()
            JsonPrimitive(engine.probeRegistry(target))
        }

        "openDisplay" -> {
            val containerId = params?.get("containerId")?.jsonPrimitive?.content
                ?: error("Missing containerId")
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

        else -> error("Unknown bridge method: $method")
    }

    private fun queryDisplayState(containerId: String): JsonObject? {
        for (name in listOf("display:moby:$containerId", "display:$containerId")) {
            val endpoint = runCatching { supervisor.find(name)?.endpoint }.getOrNull() ?: continue
            val state = runCatching { IDisplay.Stub.asInterface(endpoint).state() }.getOrNull()
                ?: continue
            return displayStateJson(containerId, state)
        }
        return null
    }

    private fun listDisplayStates(): JsonElement = buildJsonArray {
        val workers = runCatching { supervisor.listWorkers() }.getOrDefault(emptyList())
        for (info in workers) {
            if (info.role != DisplayRole.KEY) continue
            val name = info.name ?: continue
            val endpoint = runCatching { supervisor.find(name)?.endpoint }.getOrNull() ?: continue
            val state = runCatching { IDisplay.Stub.asInterface(endpoint).state() }.getOrNull()
                ?: continue
            val containerId = name.removePrefix("display:moby:").removePrefix("display:")
            add(displayStateJson(containerId, state))
        }
    }

    private fun displayStateJson(containerId: String, state: DisplayState): JsonObject =
        buildJsonObject {
            put("containerId", containerId)
            put("ready", state.ready)
            put("activeWindows", state.activeWindows)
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
            put("videoDecodeSupported", state.videoDecodeSupported)
            put("pointerLocked", state.pointerLocked)
            put("imeActive", state.imeActive)
        }

    private fun buildStatus(): JsonObject {
        val socketPath = engine.socketPath()
        val info = documentOrNull("/info")
        val version = documentOrNull("/version")
        return buildJsonObject {
            put("running", info != null)
            put("socketPath", socketPath)
            put("dockerVersion", version?.get("Version")?.jsonPrimitive?.content ?: "")
            put("apiVersion", version?.get("ApiVersion")?.jsonPrimitive?.content ?: "")
            put("os", info?.get("OperatingSystem")?.jsonPrimitive?.content ?: "Android")
            put("arch", info?.get("Architecture")?.jsonPrimitive?.content ?: "aarch64")
            for (count in COUNTS) {
                put(
                    count.replaceFirstChar { it.lowercase() },
                    info?.get(count)?.jsonPrimitive?.intOrNull ?: 0,
                )
            }
        }
    }

    /** An unreachable daemon is a status, not an error: the page shows the engine as stopped. */
    private fun documentOrNull(path: String): JsonObject? = try {
        docker.get(path).takeIf {
            it.code == 200
        }?.let { JSON.parseToJsonElement(it.body).jsonObject }
    } catch (error: IOException) {
        Log.i(TAG, "Docker $path unavailable", error)
        null
    }

    private companion object {
        const val TAG = "DashboardBridge"
        val JSON = Json { ignoreUnknownKeys = true }
        val FIRST_FRAME_TIMEOUT = 45.seconds
        val COUNTS = listOf("ContainersRunning", "ContainersPaused", "ContainersStopped", "Images")
    }
}

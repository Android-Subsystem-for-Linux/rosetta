package com.github.rosetta.app

import android.annotation.SuppressLint
import android.graphics.RectF
import android.net.Uri
import android.util.Base64
import android.util.Log
import android.webkit.WebView
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import com.github.rosetta.core.IEngine
import java.io.IOException
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * Serves one dashboard session over window.rosettaBridge: the page's requests go to [IEngine],
 * and the bridge script (assets/bridge.js) takes the host's viewport and layout commands.
 */
@SuppressLint("RequiresFeature") // DashboardBrowser checks WEB_MESSAGE_LISTENER before listening.
internal class DashboardBridge(
    private val scope: CoroutineScope,
    session: ArcaneBootstrap.Session,
    private val viewport: () -> JsonObject,
    private val onScheme: (dark: Boolean) -> Unit,
    private val onDownload: (name: String, data: ByteArray) -> Unit,
) : WebViewCompat.WebMessageListener {
    /** The first interactive page, measured in the WebView's pixels. */
    data class Frame(
        val containers: Boolean,
        val compact: Boolean,
        val title: String?,
        val titleTop: Float?,
        val nav: RectF?,
        val navRadius: Float,
        val dark: Boolean,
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
        val reduceMotion: Boolean,
    )

    @Serializable
    private class Scheme(val dark: Boolean)

    @Serializable
    private class Download(val name: String, val data: String)

    private val engine: IEngine = session.engine
    private val docker = session.docker
    private val json = Json { ignoreUnknownKeys = true }
    private val frame = CompletableDeferred<Frame>()
    private var host: JavaScriptReplyProxy? = null
    private var reported: Boolean? = null

    suspend fun firstFrame(): Frame = try {
        withTimeout(45.seconds) { frame.await() }
    } finally {
        frame.cancel()
    }

    /** Fails the wait for the first frame; false once the page has been handed over. */
    fun fail(error: Exception): Boolean = frame.completeExceptionally(error)

    fun post(message: JsonObject) {
        host?.postMessage(message.toString())
    }

    fun focusTitle() = post(buildJsonObject { put("type", "focusTitle") })

    override fun onPostMessage(
        view: WebView,
        message: WebMessageCompat,
        sourceOrigin: Uri,
        isMainFrame: Boolean,
        replyProxy: JavaScriptReplyProxy,
    ) {
        if (!isMainFrame) return
        val raw = message.data ?: return
        // SerializationException and the JSON element accessors' errors are IllegalArgumentExceptions.
        try {
            val content = json.parseToJsonElement(raw).jsonObject
            when (val type = (content["type"] as? JsonPrimitive)?.content) {
                null -> receive(content, raw, replyProxy)

                "connect" -> {
                    host = replyProxy
                    post(viewport())
                }

                "frame" -> measured(view, json.decodeFromJsonElement(content))

                "scheme" -> onScheme(json.decodeFromJsonElement<Scheme>(content).dark)

                "download" -> json.decodeFromJsonElement<Download>(content).let {
                    onDownload(it.name, Base64.decode(it.data, Base64.DEFAULT))
                }

                else -> Log.w(TAG, "Unknown bridge message type: $type")
            }
        } catch (error: IllegalArgumentException) {
            Log.w(TAG, "Malformed bridge message: ${raw.take(MAX_LOGGED)}", error)
        }
    }

    private fun receive(request: JsonObject, raw: String, replyProxy: JavaScriptReplyProxy) {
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
            } catch (error: Exception) {
                buildJsonObject {
                    put("id", id)
                    put("ok", false)
                    put("error", error.message ?: error.javaClass.simpleName)
                }
            }
            // A reply to a document that has since been replaced matches none of its requests.
            withContext(Dispatchers.Main) { replyProxy.postMessage(response.toString()) }
        }
    }

    private fun reportFirstPage(params: JsonObject) {
        if (frame.isCompleted) return
        when (val kind = (params["kind"] as? JsonPrimitive)?.content) {
            "containers", "prompt" -> {
                reported = kind == "containers"
                post(buildJsonObject { put("type", "measure") })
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
        val containers = reported ?: return
        val scale = view.width / content.width
        val measuredFrame = Frame(
            containers = containers,
            compact = content.windowClass == "compact",
            title = content.title?.text,
            titleTop = content.title?.box?.get(1)?.times(scale),
            nav = content.nav?.box?.let {
                RectF(it[0] * scale, it[1] * scale, it[2] * scale, it[3] * scale)
            },
            navRadius = (content.nav?.radius ?: 0f) * scale,
            dark = content.dark,
            reduceMotion = content.reduceMotion,
        )
        view.postVisualStateCallback(
            0,
            object : WebView.VisualStateCallback() {
                override fun onComplete(requestId: Long) {
                    frame.complete(measuredFrame)
                }
            },
        )
    }

    private fun dispatch(method: String, params: JsonObject?): JsonElement = when (method) {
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

        else -> error("Unknown bridge method: $method")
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
        }?.let { json.parseToJsonElement(it.body).jsonObject }
    } catch (error: IOException) {
        Log.i(TAG, "Docker $path unavailable", error)
        null
    }

    private companion object {
        const val TAG = "DashboardBridge"
        const val MAX_LOGGED = 200
        val COUNTS = listOf("ContainersRunning", "ContainersPaused", "ContainersStopped", "Images")
    }
}

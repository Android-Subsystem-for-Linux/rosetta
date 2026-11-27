package com.github.rosetta.app

import android.annotation.SuppressLint
import android.webkit.WebView
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.github.rosetta.core.IEngine
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/** Bridges window.rosettaBridge WebMessages from the local Arcane origin to IEngine. */
class RosettaWebBridge(
    private val scope: CoroutineScope,
    private val engine: IEngine,
    private val docker: DockerSocketClient,
    private val onFirstPage: (JsonObject) -> Unit,
) {
    private val json = Json { ignoreUnknownKeys = true }

    fun attach(webView: WebView, allowedOrigin: String) {
        if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
            WebViewCompat.addWebMessageListener(
                webView,
                BRIDGE_NAME,
                setOf(allowedOrigin),
            ) { _, message, _, isMainFrame, replyProxy ->
                if (!isMainFrame) return@addWebMessageListener
                handleMessage(message, replyProxy)
            }
        } else {
            error("WebView does not support WEB_MESSAGE_LISTENER")
        }
    }

    @SuppressLint("RequiresFeature") // attach checks WEB_MESSAGE_LISTENER before registration.
    private fun handleMessage(message: WebMessageCompat, replyProxy: JavaScriptReplyProxy) {
        val raw = message.data ?: return
        val request = runCatching { json.parseToJsonElement(raw).jsonObject }.getOrNull() ?: return
        val method = (request["method"] as? JsonPrimitive)?.content ?: return
        val params = request["params"] as? JsonObject
        if (method == "firstPage") {
            onFirstPage(params ?: JsonObject(emptyMap()))
            return
        }
        val id = (request["id"] as? JsonPrimitive)?.content ?: return
        scope.launch(Dispatchers.IO) {
            val response = try {
                val result = dispatch(method, params)
                buildJsonObject {
                    put("id", id)
                    put("ok", true)
                    put("result", result)
                }
            } catch (error: Throwable) {
                buildJsonObject {
                    put("id", id)
                    put("ok", false)
                    put("error", error.message ?: error.javaClass.simpleName)
                }
            }
            withContext(Dispatchers.Main) {
                replyProxy.postMessage(response.toString())
            }
        }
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
        val infoResp = runCatching { docker.get("/info") }.getOrNull()
        val versionResp = runCatching { docker.get("/version") }.getOrNull()
        val info = infoResp?.takeIf { it.code == 200 }
            ?.let { runCatching { json.parseToJsonElement(it.body).jsonObject }.getOrNull() }
        val version = versionResp?.takeIf { it.code == 200 }
            ?.let { runCatching { json.parseToJsonElement(it.body).jsonObject }.getOrNull() }
        return buildJsonObject {
            put("running", info != null)
            put("socketPath", socketPath)
            put("dockerVersion", version?.get("Version")?.jsonPrimitive?.content ?: "")
            put("apiVersion", version?.get("ApiVersion")?.jsonPrimitive?.content ?: "")
            put("os", info?.get("OperatingSystem")?.jsonPrimitive?.content ?: "Android")
            put("arch", info?.get("Architecture")?.jsonPrimitive?.content ?: "aarch64")
            put(
                "containersRunning",
                info?.get("ContainersRunning")?.jsonPrimitive?.intOrNull ?: 0,
            )
            put(
                "containersPaused",
                info?.get("ContainersPaused")?.jsonPrimitive?.intOrNull ?: 0,
            )
            put(
                "containersStopped",
                info?.get("ContainersStopped")?.jsonPrimitive?.intOrNull ?: 0,
            )
            put("images", info?.get("Images")?.jsonPrimitive?.intOrNull ?: 0)
        }
    }

    private companion object {
        const val BRIDGE_NAME = "rosettaBridge"
    }
}

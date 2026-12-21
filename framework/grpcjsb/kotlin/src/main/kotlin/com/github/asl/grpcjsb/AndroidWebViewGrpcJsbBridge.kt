package com.github.asl.grpcjsb

import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.Base64
import android.util.Log
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.core.net.toUri
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.ScriptHandler
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import io.grpc.Attributes

/**
 * Attaches a [GrpcJsbServer] to an Android [WebView] across three capability tiers down to stock
 * Android 10 (API 29, Chromium 74):
 * 1. `WEB_MESSAGE_LISTENER` + `WEB_MESSAGE_ARRAY_BUFFER` (WebView 116+): zero-Base64 binary frames.
 * 2. `WEB_MESSAGE_LISTENER` Base64 (WebView 82–115).
 * 3. `@JavascriptInterface` + `evaluateJavascript` Base64 (WebView 74–81).
 */
class AndroidWebViewGrpcJsbBridge private constructor(
    private val webView: WebView,
    private val originMatcher: (Uri) -> Boolean,
    private val requireMainFrame: Boolean,
    private val useWebMessageListener: Boolean,
    private val useBinaryFrames: Boolean,
    val supportsDocumentStartScript: Boolean,
    val bootstrapScript: String,
    initialServer: GrpcJsbServer?,
    initialAttributes: Attributes,
) : AutoCloseable {
    private val mainHandler = Handler(Looper.getMainLooper())
    private var server: GrpcJsbServer? = initialServer
    private var attributes: Attributes = initialAttributes
    private var scriptHandler: ScriptHandler? = null
    private var activeReplyProxy: JavaScriptReplyProxy? = null
    private var activeConnection: GrpcJsbServer.Connection? = null
    private var detached = false

    private val legacyTransport = GrpcJsbFrameTransport { frameBytes ->
        val encoded = Base64.encodeToString(frameBytes, Base64.NO_WRAP)
        mainHandler.post {
            if (detached) return@post
            webView.evaluateJavascript(
                "window.$LEGACY_DELIVER_FN&&window.$LEGACY_DELIVER_FN('$encoded')",
                null,
            )
        }
    }

    private fun install(allowedOrigins: Set<String>) {
        if (useWebMessageListener &&
            WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)
        ) {
            WebViewCompat.addWebMessageListener(
                webView,
                WEB_MESSAGE_OBJECT_NAME,
                allowedOrigins,
                ::onWebMessage,
            )
        } else {
            webView.addJavascriptInterface(LegacyInterface(), LEGACY_INTERFACE_NAME)
        }
        if (supportsDocumentStartScript &&
            WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)
        ) {
            scriptHandler = WebViewCompat.addDocumentStartJavaScript(
                webView,
                bootstrapScript,
                allowedOrigins,
            )
        }
    }

    /** Binds a new [GrpcJsbServer] (e.g. when loading a fresh session into a prewarmed WebView). */
    fun setServer(nextServer: GrpcJsbServer?, nextAttributes: Attributes = Attributes.EMPTY) {
        resetConnection()
        server = nextServer
        attributes = nextAttributes
    }

    /** Closes the active document's gRPC connection and cancels all in-flight RPCs. */
    fun resetConnection() {
        activeReplyProxy = null
        activeConnection?.close()
        activeConnection = null
    }

    override fun close() {
        if (detached) return
        detached = true
        resetConnection()
        scriptHandler?.remove()
        scriptHandler = null
        if (useWebMessageListener &&
            WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)
        ) {
            WebViewCompat.removeWebMessageListener(webView, WEB_MESSAGE_OBJECT_NAME)
        } else {
            webView.removeJavascriptInterface(LEGACY_INTERFACE_NAME)
        }
    }

    private fun onWebMessage(
        from: WebView,
        message: WebMessageCompat,
        sourceOrigin: Uri,
        isMainFrame: Boolean,
        replyProxy: JavaScriptReplyProxy,
    ) {
        if (detached || from !== webView || (requireMainFrame && !isMainFrame) ||
            !originMatcher(sourceOrigin)
        ) {
            return
        }
        val activeServer = server ?: return
        val frameBytes = extractFrameBytes(message) ?: return
        val connection = ensureWebMessageConnection(activeServer, replyProxy, sourceOrigin)
        connection.onClientFrame(frameBytes)
    }

    private fun extractFrameBytes(message: WebMessageCompat): ByteArray? = when {
        message.type == WebMessageCompat.TYPE_ARRAY_BUFFER &&
            WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER) ->
            message.arrayBuffer

        message.type == WebMessageCompat.TYPE_STRING ->
            message.data?.let(::decodeBase64OrNull)

        else -> null
    }

    private fun ensureWebMessageConnection(
        activeServer: GrpcJsbServer,
        replyProxy: JavaScriptReplyProxy,
        sourceOrigin: Uri,
    ): GrpcJsbServer.Connection {
        val existing = activeConnection
        if (existing != null && activeReplyProxy === replyProxy) {
            return existing
        }
        existing?.close()
        activeReplyProxy = replyProxy
        val transport = GrpcJsbFrameTransport { frameBytes ->
            mainHandler.post {
                if (detached || activeReplyProxy !== replyProxy) return@post
                if (useBinaryFrames &&
                    WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER)
                ) {
                    replyProxy.postMessage(frameBytes)
                } else {
                    replyProxy.postMessage(Base64.encodeToString(frameBytes, Base64.NO_WRAP))
                }
            }
        }
        return activeServer.openConnection(
            transport = transport,
            attributes = attributes,
            authority = sourceOrigin.toString(),
        ).also { activeConnection = it }
    }

    private inner class LegacyInterface {
        @JavascriptInterface
        fun postMessage(base64Frame: String) {
            mainHandler.post {
                if (detached) return@post
                val currentUrl = webView.url ?: return@post
                val origin = currentUrl.toUri()
                if (!originMatcher(origin)) {
                    Log.w(TAG, "Rejected legacy grpcjsb frame from $currentUrl")
                    return@post
                }
                val activeServer = server ?: return@post
                val frameBytes = decodeBase64OrNull(base64Frame) ?: return@post
                val connection = activeConnection ?: activeServer.openConnection(
                    transport = legacyTransport,
                    attributes = attributes,
                    authority = origin.toString(),
                ).also { activeConnection = it }
                connection.onClientFrame(frameBytes)
            }
        }
    }

    private fun decodeBase64OrNull(encoded: String): ByteArray? = try {
        Base64.decode(encoded, Base64.DEFAULT)
    } catch (error: IllegalArgumentException) {
        Log.w(TAG, "Malformed Base64 grpcjsb frame", error)
        null
    }

    companion object {
        private const val TAG = "GrpcJsbBridge"
        const val BOOTSTRAP_ASSET = "grpcjsb/bootstrap.js"
        const val WEB_MESSAGE_OBJECT_NAME = "__aslGrpcJsb"
        const val LEGACY_INTERFACE_NAME = "__aslGrpcJsbNative"
        private const val BINARY_FLAG_PROPERTY = "__aslGrpcJsbBinary"
        private const val LEGACY_DELIVER_FN = "__aslGrpcJsbDeliver"

        fun attach(
            webView: WebView,
            allowedOrigins: Set<String>,
            originMatcher: (Uri) -> Boolean,
            server: GrpcJsbServer? = null,
            attributes: Attributes = Attributes.EMPTY,
            requireMainFrame: Boolean = true,
        ): AndroidWebViewGrpcJsbBridge {
            val useWebMessageListener =
                WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)
            val useBinaryFrames = useWebMessageListener &&
                WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER)
            val supportsDocumentStart =
                WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)
            val rawBootstrap = webView.context.applicationContext.assets
                .open(BOOTSTRAP_ASSET)
                .bufferedReader()
                .use { it.readText() }
            val script = if (useBinaryFrames) {
                "window.$BINARY_FLAG_PROPERTY=true;\n$rawBootstrap"
            } else {
                rawBootstrap
            }
            return AndroidWebViewGrpcJsbBridge(
                webView = webView,
                originMatcher = originMatcher,
                requireMainFrame = requireMainFrame,
                useWebMessageListener = useWebMessageListener,
                useBinaryFrames = useBinaryFrames,
                supportsDocumentStartScript = supportsDocumentStart,
                bootstrapScript = script,
                initialServer = server,
                initialAttributes = attributes,
            ).apply {
                install(allowedOrigins)
            }
        }
    }
}

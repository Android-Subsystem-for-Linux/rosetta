package com.github.asl.grpcjsb.webview

import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.Base64
import android.util.Log
import android.webkit.CookieManager
import android.webkit.JavascriptInterface
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import androidx.core.net.toUri
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.ScriptHandler
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.github.asl.grpcjsb.GrpcJsbFrameTransport
import com.github.asl.grpcjsb.GrpcJsbServer
import io.grpc.Attributes
import java.util.concurrent.ConcurrentHashMap

/**
 * Attaches a [GrpcJsbServer] to an Android [WebView] across three capability tiers down to stock
 * Android 10 (API 29, Chromium 74), managing both transport framing and document-start script
 * injection (`DOCUMENT_START_SCRIPT` on WebView 106+, or `<head>` fallback via [interceptRequest]
 * on WebView 74–105):
 * 1. `WEB_MESSAGE_LISTENER` + `WEB_MESSAGE_ARRAY_BUFFER` (WebView 116+): zero-Base64 binary frames.
 * 2. `WEB_MESSAGE_LISTENER` Base64 (WebView 82–115).
 * 3. `@JavascriptInterface` + `evaluateJavascript` Base64 (WebView 74–81).
 */
class AndroidWebViewGrpcJsbBridge private constructor(
    private val webView: WebView,
    private val originPolicy: WebViewOriginPolicy,
    private val requireMainFrame: Boolean,
    val transportTier: TransportTier,
    val supportsDocumentStartScript: Boolean,
    private val documentStartScripts: List<String>,
    private val htmlInjector: WebViewHtmlScriptInjector?,
    initialServer: GrpcJsbServer?,
    initialAttributes: Attributes,
) : AutoCloseable {
    enum class TransportTier {
        WEB_MESSAGE_BINARY,
        WEB_MESSAGE_BASE64,
        LEGACY_JS_INTERFACE,
    }

    class Builder internal constructor(private val webView: WebView) {
        private var originPolicy: WebViewOriginPolicy? = null
        private var server: GrpcJsbServer? = null
        private var attributes: Attributes = Attributes.EMPTY
        private var requireMainFrame: Boolean = true
        private val extraScripts = ArrayList<String>()
        private var documentFetcher: WebViewDocumentFetcher = WebViewDocumentFetcher.DEFAULT
        private var cookieManager: CookieManager? = null

        fun allowedOrigins(policy: WebViewOriginPolicy): Builder = apply {
            originPolicy = policy
        }

        fun allowedOrigins(vararg rules: String): Builder = allowedOrigins(
            WebViewOriginPolicy.of(*rules),
        )

        fun server(server: GrpcJsbServer?, attributes: Attributes = Attributes.EMPTY): Builder =
            apply {
                this.server = server
                this.attributes = attributes
            }

        fun requireMainFrame(required: Boolean): Builder = apply {
            requireMainFrame = required
        }

        /** Registers an additional script executed immediately after `grpcjsb` bootstrap. */
        fun addDocumentStartScript(script: String): Builder = apply {
            extraScripts += script
        }

        /** Loads and caches an APK asset script executed immediately after `grpcjsb` bootstrap. */
        fun addDocumentStartAsset(assetPath: String): Builder = apply {
            extraScripts += loadCachedAsset(webView.context.applicationContext, assetPath)
        }

        /** Overrides the HTTP fetcher used for `<head>` injection on WebView 74–105. */
        fun documentFetcher(fetcher: WebViewDocumentFetcher): Builder = apply {
            documentFetcher = fetcher
        }

        /** Overrides the [CookieManager] used for `<head>` injection on WebView 74–105. */
        fun cookieManager(manager: CookieManager): Builder = apply {
            cookieManager = manager
        }

        fun attach(): AndroidWebViewGrpcJsbBridge {
            val policy = requireNotNull(originPolicy) {
                "AndroidWebViewGrpcJsbBridge requires allowedOrigins"
            }
            val useWebMessage =
                WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)
            val useBinary = useWebMessage &&
                WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER)
            val tier = when {
                useBinary -> TransportTier.WEB_MESSAGE_BINARY
                useWebMessage -> TransportTier.WEB_MESSAGE_BASE64
                else -> TransportTier.LEGACY_JS_INTERFACE
            }
            val supportsDocStart =
                WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)
            val appContext = webView.context.applicationContext
            val rawBootstrap = loadCachedAsset(appContext, BOOTSTRAP_ASSET)
            val bootstrap = if (tier == TransportTier.WEB_MESSAGE_BINARY) {
                "window.$BINARY_FLAG_PROPERTY=true;\n$rawBootstrap"
            } else {
                rawBootstrap
            }
            val scripts = buildList(extraScripts.size + 1) {
                add(bootstrap)
                addAll(extraScripts)
            }
            val injector = if (supportsDocStart) {
                null
            } else {
                WebViewHtmlScriptInjector(
                    originPolicy = policy,
                    cookieManager = cookieManager ?: CookieManager.getInstance(),
                    fetcher = documentFetcher,
                    scriptsProvider = { scripts },
                )
            }
            return AndroidWebViewGrpcJsbBridge(
                webView = webView,
                originPolicy = policy,
                requireMainFrame = requireMainFrame,
                transportTier = tier,
                supportsDocumentStartScript = supportsDocStart,
                documentStartScripts = scripts,
                htmlInjector = injector,
                initialServer = server,
                initialAttributes = attributes,
            ).apply { install() }
        }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private val scriptHandlers = ArrayList<ScriptHandler>()
    private var server: GrpcJsbServer? = initialServer
    private var attributes: Attributes = initialAttributes
    private var activeReplyProxy: JavaScriptReplyProxy? = null
    private var activeConnection: GrpcJsbServer.Connection? = null
    private var connectionGeneration = 0L
    private var detached = false

    private fun install() {
        val allowedRules = originPolicy.rules
        if (transportTier != TransportTier.LEGACY_JS_INTERFACE &&
            WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)
        ) {
            WebViewCompat.addWebMessageListener(
                webView,
                WEB_MESSAGE_OBJECT_NAME,
                allowedRules,
                ::onWebMessage,
            )
        } else {
            webView.addJavascriptInterface(LegacyInterface(), LEGACY_INTERFACE_NAME)
        }
        if (supportsDocumentStartScript &&
            WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)
        ) {
            for (script in documentStartScripts) {
                scriptHandlers += WebViewCompat.addDocumentStartJavaScript(
                    webView,
                    script,
                    allowedRules,
                )
            }
        }
    }

    /** Binds a new [GrpcJsbServer] (e.g. when loading a fresh session into a prewarmed WebView). */
    fun setServer(nextServer: GrpcJsbServer?, nextAttributes: Attributes = Attributes.EMPTY) {
        resetConnection()
        server = nextServer
        attributes = nextAttributes
    }

    /** Resets the active document connection when [view] begins loading a new document. */
    fun onPageStarted(view: WebView) {
        if (view === webView) {
            resetConnection()
        }
    }

    /**
     * Fallback HTML `<head>` injector for `WebViewClient.shouldInterceptRequest`. Returns `null`
     * immediately on WebView 106+ where `DOCUMENT_START_SCRIPT` is supported natively.
     */
    fun interceptRequest(request: WebResourceRequest): WebResourceResponse? =
        htmlInjector?.intercept(request)

    /** Closes the active document's gRPC connection and cancels all in-flight RPCs. */
    fun resetConnection() {
        connectionGeneration++
        activeReplyProxy = null
        activeConnection?.close()
        activeConnection = null
    }

    override fun close() {
        if (detached) return
        detached = true
        resetConnection()
        for (handler in scriptHandlers) {
            handler.remove()
        }
        scriptHandlers.clear()
        if (transportTier != TransportTier.LEGACY_JS_INTERFACE &&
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
            !originPolicy.matches(sourceOrigin)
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
        resetConnection()
        activeReplyProxy = replyProxy
        val generation = connectionGeneration
        val sendBinary = transportTier == TransportTier.WEB_MESSAGE_BINARY &&
            WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER)
        val transport = GrpcJsbFrameTransport { frameBytes ->
            if (sendBinary) {
                mainHandler.post {
                    if (detached || connectionGeneration != generation) return@post
                    replyProxy.postMessage(frameBytes)
                }
            } else {
                val encoded = Base64.encodeToString(frameBytes, Base64.NO_WRAP)
                mainHandler.post {
                    if (detached || connectionGeneration != generation) return@post
                    replyProxy.postMessage(encoded)
                }
            }
        }
        return activeServer.openConnection(
            transport = transport,
            attributes = attributes,
            authority = sourceOrigin.toString(),
        ).also { activeConnection = it }
    }

    private fun ensureLegacyConnection(
        activeServer: GrpcJsbServer,
        origin: Uri,
    ): GrpcJsbServer.Connection {
        activeConnection?.let { return it }
        val generation = connectionGeneration
        val transport = GrpcJsbFrameTransport { frameBytes ->
            val encoded = Base64.encodeToString(frameBytes, Base64.NO_WRAP)
            mainHandler.post {
                if (detached || connectionGeneration != generation) return@post
                webView.evaluateJavascript(
                    "window.$LEGACY_DELIVER_FN&&window.$LEGACY_DELIVER_FN('$encoded')",
                    null,
                )
            }
        }
        return activeServer.openConnection(
            transport = transport,
            attributes = attributes,
            authority = origin.toString(),
        ).also { activeConnection = it }
    }

    private inner class LegacyInterface {
        @JavascriptInterface
        fun postMessage(base64Frame: String) {
            mainHandler.post {
                if (detached) return@post
                val currentUrl = webView.url ?: return@post
                val origin = currentUrl.toUri()
                if (!originPolicy.matches(origin)) {
                    Log.w(TAG, "Rejected legacy grpcjsb frame from $currentUrl")
                    return@post
                }
                val activeServer = server ?: return@post
                val frameBytes = decodeBase64OrNull(base64Frame) ?: return@post
                ensureLegacyConnection(activeServer, origin).onClientFrame(frameBytes)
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
        private val assetCache = ConcurrentHashMap<String, String>()

        fun builder(webView: WebView): Builder = Builder(webView)

        private fun loadCachedAsset(appContext: Context, assetPath: String): String =
            assetCache.computeIfAbsent(assetPath) { path ->
                appContext.assets.open(path).bufferedReader().use { it.readText() }
            }
    }
}

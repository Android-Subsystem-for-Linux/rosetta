package com.github.rosetta.app

import android.content.ActivityNotFoundException
import android.content.Intent
import android.util.Log
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.core.net.toUri
import java.io.IOException
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.json.JSONArray
import org.json.JSONObject

/** Owns the first interactive frame of one dashboard document, including its failure. */
internal class ArcanePage(val view: WebView, private val viewport: () -> String) :
    WebViewClient() {
    data class Frame(
        val titleTop: Int?,
        val dark: Boolean,
        val reduceMotion: Boolean,
        val containers: Boolean,
    )

    private val firstFrame = CompletableDeferred<Frame>()
    private val origin = ArcaneBootstrap.ARCANE_ORIGIN.toUri()

    suspend fun open(url: String): Frame {
        view.loadUrl(url)
        return try {
            withTimeout(45.seconds) { firstFrame.await() }
        } finally {
            firstFrame.cancel()
        }
    }

    fun pageReported(params: JsonObject) {
        if (firstFrame.isCompleted) return
        when (val kind = (params["kind"] as? JsonPrimitive)?.content) {
            "containers", "prompt" -> prepareFrame(kind == "containers")

            "error" -> fail(
                (params["detail"] as? JsonPrimitive)?.content ?: "Missing first-page error detail",
            )

            else -> fail("Unknown first-page kind: $kind")
        }
    }

    private fun prepareFrame(containers: Boolean) {
        val label = JSONObject.quote(view.context.getString(R.string.containers))
        val script = """
            (() => {
                ${viewport()}
                const title = document.querySelector('main h1');
                const compact = r.dataset.windowClass === 'compact' && r.dataset.rosettaPosture === 'flat';
                const aligned = $containers && compact && title?.textContent.trim() === $label;
                const top = aligned ? title.getBoundingClientRect().top / innerWidth : null;
                const reduced = r.classList.contains('reduce-effects') || matchMedia('(prefers-reduced-motion: reduce)').matches;
                return [top, getComputedStyle(r).colorScheme === 'dark', reduced];
            })()
        """.trimIndent()
        view.evaluateJavascript(script) { raw ->
            if (firstFrame.isCompleted) return@evaluateJavascript
            val frame = runCatching {
                val geometry = JSONArray(raw)
                val top = (geometry.opt(0) as? Number)?.let { (it.toDouble() * view.width).toInt() }
                Frame(top, geometry.getBoolean(1), geometry.getBoolean(2), containers)
            }.getOrElse {
                fail("Invalid first-page layout at ${view.url}: $raw")
                return@evaluateJavascript
            }
            view.postVisualStateCallback(
                0,
                object : WebView.VisualStateCallback() {
                    override fun onComplete(requestId: Long) {
                        firstFrame.complete(frame)
                    }
                },
            )
        }
    }

    fun updateViewport() {
        if (view.url != null) view.evaluateJavascript("(() => { ${viewport()} })()", null)
    }

    override fun onPageFinished(view: WebView, url: String) = updateViewport()

    override fun onReceivedError(
        view: WebView,
        request: WebResourceRequest,
        error: WebResourceError,
    ) {
        if (request.isForMainFrame) fail("${request.url}: ${error.errorCode} ${error.description}")
    }

    override fun onReceivedHttpError(
        view: WebView,
        request: WebResourceRequest,
        errorResponse: WebResourceResponse,
    ) {
        if (request.isForMainFrame) {
            fail(
                "${request.url}: HTTP ${errorResponse.statusCode} ${errorResponse.reasonPhrase}",
            )
        }
    }

    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
        val url = request.url
        if (url.scheme == origin.scheme && url.host == origin.host &&
            url.port == origin.port
        ) {
            return false
        }
        if (url.scheme != "http" && url.scheme != "https") return false
        try {
            view.context.startActivity(Intent(Intent.ACTION_VIEW, url))
        } catch (error: ActivityNotFoundException) {
            Log.w("ArcanePage", "No application can open $url", error)
        }
        return true
    }

    private fun fail(detail: String) {
        firstFrame.completeExceptionally(IOException(detail))
    }
}

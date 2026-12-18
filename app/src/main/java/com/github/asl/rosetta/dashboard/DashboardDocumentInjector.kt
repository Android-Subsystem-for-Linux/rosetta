package com.github.asl.rosetta.dashboard

import android.util.Log
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import com.github.asl.rosetta.arcane.ArcaneBootstrap
import java.io.ByteArrayInputStream
import java.io.IOException
import java.util.concurrent.TimeUnit
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response

/**
 * Fetches same-origin HTML documents directly and injects the bridge script into `<head>` for
 * WebViews that lack `WebViewFeature.DOCUMENT_START_SCRIPT` (Android 10 / Chromium 74–105).
 */
internal class DashboardDocumentInjector(
    private val cookieManager: CookieManager,
    baseHttpClient: OkHttpClient,
    private val loadScript: () -> String,
) {
    private val httpClient = baseHttpClient.newBuilder()
        .followRedirects(false)
        .connectTimeout(INTERCEPT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        .readTimeout(INTERCEPT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        .build()

    fun intercept(request: WebResourceRequest): WebResourceResponse? {
        val urlString = request.url.toString()
        val builder = try {
            Request.Builder().url(urlString).get()
        } catch (error: IllegalArgumentException) {
            Log.w(TAG, "Failed opening $urlString for bridge injection", error)
            return null
        }
        var hasCookieHeader = false
        for ((name, value) in request.requestHeaders) {
            if (name.equals("Accept-Encoding", ignoreCase = true) ||
                name.equals("If-None-Match", ignoreCase = true) ||
                name.equals("If-Modified-Since", ignoreCase = true)
            ) {
                continue
            }
            if (name.equals("Cookie", ignoreCase = true)) hasCookieHeader = true
            builder.header(name, value)
        }
        builder.header("Accept-Encoding", "identity")
        if (!hasCookieHeader) {
            cookieManager.getCookie(urlString)?.let { builder.header("Cookie", it) }
        }
        return try {
            httpClient.newCall(builder.build()).execute().use { response ->
                val contentType = response.header("Content-Type").orEmpty()
                if (response.code != 200 ||
                    !contentType.startsWith("text/html", ignoreCase = true)
                ) {
                    return null
                }
                ArcaneBootstrap.syncResponseCookies(
                    cookieManager,
                    urlString,
                    response.headers("Set-Cookie"),
                )
                val html = response.body.string()
                val injected = injectBridgeScript(html, loadScript()).toByteArray(Charsets.UTF_8)
                WebResourceResponse(
                    "text/html",
                    "UTF-8",
                    response.code,
                    response.message.ifEmpty { "OK" },
                    buildResponseHeaders(response),
                    ByteArrayInputStream(injected),
                )
            }
        } catch (error: IOException) {
            Log.w(TAG, "Failed reading $urlString for bridge injection", error)
            null
        }
    }

    private fun buildResponseHeaders(response: Response): Map<String, String> {
        val headers = LinkedHashMap<String, String>()
        for ((key, values) in response.headers.toMultimap()) {
            if (values.isEmpty()) continue
            if (key.equals("Content-Length", ignoreCase = true) ||
                key.equals("Content-Encoding", ignoreCase = true) ||
                key.equals("Transfer-Encoding", ignoreCase = true) ||
                key.equals("Set-Cookie", ignoreCase = true) ||
                key.equals("Cache-Control", ignoreCase = true)
            ) {
                continue
            }
            headers[key] = values.joinToString(", ")
        }
        headers["Cache-Control"] = "no-store"
        return headers
    }

    private companion object {
        const val TAG = "DashboardDocInjector"
        const val INTERCEPT_TIMEOUT_MS = 10_000L
        val HEAD_OPEN_TAG = Regex("<head(?:\\s[^>]*)?>", RegexOption.IGNORE_CASE)

        fun injectBridgeScript(html: String, bridgeScript: String): String {
            val match = HEAD_OPEN_TAG.find(html) ?: return html
            val insertAt = match.range.last + 1
            return buildString(html.length + bridgeScript.length + 17) {
                append(html, 0, insertAt)
                append("<script>")
                append(bridgeScript)
                append("</script>")
                append(html, insertAt, html.length)
            }
        }
    }
}

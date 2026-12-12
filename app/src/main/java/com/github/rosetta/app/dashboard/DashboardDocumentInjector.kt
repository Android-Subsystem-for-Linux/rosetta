package com.github.rosetta.app.dashboard

import android.util.Log
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import java.io.ByteArrayInputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URL

/**
 * Injects the dashboard bridge script into same-origin main-frame HTML on WebViews lacking
 * `DOCUMENT_START_SCRIPT` (Chromium 74–105), preserving document-start execution timing.
 */
internal class DashboardDocumentInjector(
    private val cookieManager: CookieManager,
    private val loadScript: () -> String,
) {
    fun intercept(request: WebResourceRequest): WebResourceResponse? {
        val urlString = request.url.toString()
        val connection = try {
            URL(urlString).openConnection(Proxy.NO_PROXY) as HttpURLConnection
        } catch (error: IOException) {
            Log.w(TAG, "Failed opening $urlString for bridge injection", error)
            return null
        }
        connection.instanceFollowRedirects = false
        connection.connectTimeout = INTERCEPT_TIMEOUT_MS
        connection.readTimeout = INTERCEPT_TIMEOUT_MS
        var hasCookieHeader = false
        for ((name, value) in request.requestHeaders) {
            if (name.equals("Accept-Encoding", ignoreCase = true) ||
                name.equals("If-None-Match", ignoreCase = true) ||
                name.equals("If-Modified-Since", ignoreCase = true)
            ) {
                continue
            }
            if (name.equals("Cookie", ignoreCase = true)) hasCookieHeader = true
            connection.setRequestProperty(name, value)
        }
        connection.setRequestProperty("Accept-Encoding", "identity")
        if (!hasCookieHeader) {
            cookieManager.getCookie(urlString)?.let { connection.setRequestProperty("Cookie", it) }
        }
        return try {
            val status = connection.responseCode
            val contentType = connection.contentType.orEmpty()
            if (status != HttpURLConnection.HTTP_OK ||
                !contentType.startsWith("text/html", ignoreCase = true)
            ) {
                return null
            }
            forwardResponseCookies(urlString, connection)
            val html = connection.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
            val injected = injectBridgeScript(html, loadScript()).toByteArray(Charsets.UTF_8)
            val headers = buildResponseHeaders(connection)
            WebResourceResponse(
                "text/html",
                "UTF-8",
                status,
                connection.responseMessage?.ifEmpty { "OK" } ?: "OK",
                headers,
                ByteArrayInputStream(injected),
            )
        } catch (error: IOException) {
            Log.w(TAG, "Failed reading $urlString for bridge injection", error)
            null
        } finally {
            connection.disconnect()
        }
    }

    private fun forwardResponseCookies(url: String, connection: HttpURLConnection) {
        val cookies = connection.headerFields
            .filterKeys { it.equals("Set-Cookie", ignoreCase = true) }
            .values.flatten()
        if (cookies.isEmpty()) return
        for (cookie in cookies) cookieManager.setCookie(url, cookie)
        cookieManager.flush()
    }

    private fun buildResponseHeaders(connection: HttpURLConnection): Map<String, String> {
        val headers = LinkedHashMap<String, String>()
        for ((key, values) in connection.headerFields) {
            if (key == null || values.isEmpty()) continue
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
        const val INTERCEPT_TIMEOUT_MS = 10_000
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

package com.github.asl.grpcjsb.webview

import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import java.io.ByteArrayInputStream

/**
 * Intercepts same-origin main-frame HTML documents and injects document-start scripts into `<head>`
 * for WebViews lacking `WebViewFeature.DOCUMENT_START_SCRIPT` (Chromium 74–105).
 */
internal class WebViewHtmlScriptInjector(
    private val originPolicy: WebViewOriginPolicy,
    private val cookieManager: CookieManager,
    private val fetcher: WebViewDocumentFetcher,
    private val scriptsProvider: () -> List<String>,
) {
    fun intercept(request: WebResourceRequest): WebResourceResponse? {
        if (!request.isForMainFrame ||
            request.method != "GET" ||
            !originPolicy.matches(request.url)
        ) {
            return null
        }
        val urlString = request.url.toString()
        val requestHeaders = sanitizeRequestHeaders(
            rawHeaders = request.requestHeaders,
            cookieHeader = cookieManager.getCookie(urlString),
        )
        val document = fetcher.fetch(urlString, requestHeaders) ?: return null
        if (document.statusCode != HTTP_OK ||
            !document.contentType.startsWith("text/html", ignoreCase = true)
        ) {
            return null
        }
        syncSetCookies(urlString, document.headers)
        val injected = injectScriptsIntoHead(document.body, scriptsProvider())
            .toByteArray(Charsets.UTF_8)
        return WebResourceResponse(
            "text/html",
            "UTF-8",
            document.statusCode,
            document.reasonPhrase.ifEmpty { "OK" },
            filterResponseHeaders(document.headers),
            ByteArrayInputStream(injected),
        )
    }

    private fun syncSetCookies(url: String, headers: Map<String, List<String>>) {
        var any = false
        for ((key, values) in headers) {
            if (!key.equals("Set-Cookie", ignoreCase = true)) continue
            for (cookie in values) {
                cookieManager.setCookie(url, cookie)
                any = true
            }
        }
        if (any) {
            cookieManager.flush()
        }
    }

    internal companion object {
        private const val HTTP_OK = 200
        private val HEAD_OPEN_TAG = Regex("<head(?:\\s[^>]*)?>", RegexOption.IGNORE_CASE)

        fun sanitizeRequestHeaders(
            rawHeaders: Map<String, String>,
            cookieHeader: String?,
        ): Map<String, String> {
            val out = LinkedHashMap<String, String>(rawHeaders.size + 2)
            var hasCookie = false
            for ((name, value) in rawHeaders) {
                if (name.equals("Accept-Encoding", ignoreCase = true) ||
                    name.equals("If-None-Match", ignoreCase = true) ||
                    name.equals("If-Modified-Since", ignoreCase = true)
                ) {
                    continue
                }
                if (name.equals("Cookie", ignoreCase = true)) {
                    hasCookie = true
                }
                out[name] = value
            }
            out["Accept-Encoding"] = "identity"
            if (!hasCookie && !cookieHeader.isNullOrEmpty()) {
                out["Cookie"] = cookieHeader
            }
            return out
        }

        fun filterResponseHeaders(rawHeaders: Map<String, List<String>>): Map<String, String> {
            val out = LinkedHashMap<String, String>(rawHeaders.size + 1)
            for ((key, values) in rawHeaders) {
                if (values.isEmpty()) continue
                if (key.equals("Content-Length", ignoreCase = true) ||
                    key.equals("Content-Encoding", ignoreCase = true) ||
                    key.equals("Transfer-Encoding", ignoreCase = true) ||
                    key.equals("Set-Cookie", ignoreCase = true) ||
                    key.equals("Cache-Control", ignoreCase = true)
                ) {
                    continue
                }
                out[key] = values.joinToString(", ")
            }
            out["Cache-Control"] = "no-store"
            return out
        }

        fun injectScriptsIntoHead(html: String, scripts: List<String>): String {
            if (scripts.isEmpty()) return html
            val match = HEAD_OPEN_TAG.find(html) ?: return html
            val insertAt = match.range.last + 1
            val combined = scripts.joinToString("\n")
            return buildString(html.length + combined.length + 17) {
                append(html, 0, insertAt)
                append("<script>")
                append(combined)
                append("</script>")
                append(html, insertAt, html.length)
            }
        }
    }
}

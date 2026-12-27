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
        val charset = parseCharset(document.contentType)
        val injected = injectScriptsIntoHead(document.body, scriptsProvider())
            .toByteArray(charset)
        return WebResourceResponse(
            "text/html",
            charset.name(),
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
        private val CHARSET_PARAM =
            Regex("(?:^|;)\\s*charset\\s*=\\s*\"?([^;\"]+)\"?", RegexOption.IGNORE_CASE)

        fun parseCharset(contentType: String): java.nio.charset.Charset {
            val name = CHARSET_PARAM.find(contentType)?.groupValues?.get(1)?.trim()
            if (name.isNullOrEmpty()) return Charsets.UTF_8
            return try {
                java.nio.charset.Charset.forName(name)
            } catch (_: IllegalArgumentException) {
                Charsets.UTF_8
            }
        }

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
            val insertAt = findHeadInsertOffset(html) ?: return html
            val combined = scripts.joinToString("\n")
            return buildString(html.length + combined.length + 17) {
                append(html, 0, insertAt)
                append("<script>")
                append(combined)
                append("</script>")
                append(html, insertAt, html.length)
            }
        }

        private fun findHeadInsertOffset(html: String): Int? {
            var i = 0
            while (i < html.length) {
                val lt = html.indexOf('<', i)
                if (lt < 0) return null
                if (html.startsWith("<!--", lt)) {
                    val end = html.indexOf("-->", lt + 4)
                    if (end < 0) return null
                    i = end + 3
                    continue
                }
                val endOffset = matchHeadOpenTagEnd(html, lt)
                if (endOffset != null) return endOffset
                i = lt + 1
            }
            return null
        }

        private fun matchHeadOpenTagEnd(html: String, lt: Int): Int? {
            val tagEnd = lt + 5
            if (tagEnd >= html.length ||
                !html.regionMatches(lt, "<head", 0, 5, ignoreCase = true)
            ) {
                return null
            }
            val boundary = html[tagEnd]
            if (boundary != '>' && !boundary.isWhitespace()) return null
            val gt = html.indexOf('>', tagEnd)
            return if (gt >= 0) gt + 1 else null
        }
    }
}

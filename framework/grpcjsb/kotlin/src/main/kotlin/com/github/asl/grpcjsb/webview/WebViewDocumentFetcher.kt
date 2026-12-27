package com.github.asl.grpcjsb.webview

import android.util.Log
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL

/**
 * Fetches same-origin HTML documents for `<head>` script injection on WebViews lacking
 * `WebViewFeature.DOCUMENT_START_SCRIPT` (Android 10 / Chromium 74–105).
 */
fun interface WebViewDocumentFetcher {
    fun fetch(url: String, requestHeaders: Map<String, String>): FetchedHtmlDocument?

    companion object {
        private const val TAG = "GrpcJsbDocFetcher"
        private const val TIMEOUT_MS = 10_000

        /** Default [HttpURLConnection]-backed fetcher requiring no third-party HTTP client. */
        val DEFAULT: WebViewDocumentFetcher = WebViewDocumentFetcher { url, requestHeaders ->
            val connection = try {
                (URL(url).openConnection() as? HttpURLConnection)
                    ?: return@WebViewDocumentFetcher null
            } catch (error: IOException) {
                Log.w(TAG, "Failed opening $url for script injection", error)
                return@WebViewDocumentFetcher null
            }
            try {
                connection.requestMethod = "GET"
                connection.instanceFollowRedirects = false
                connection.connectTimeout = TIMEOUT_MS
                connection.readTimeout = TIMEOUT_MS
                for ((name, value) in requestHeaders) {
                    connection.setRequestProperty(name, value)
                }
                val code = connection.responseCode
                val contentType = connection.contentType.orEmpty()
                val headers = LinkedHashMap<String, List<String>>()
                for ((key, values) in connection.headerFields) {
                    if (key != null && values != null) {
                        headers[key] = values
                    }
                }
                val body = if (code == HttpURLConnection.HTTP_OK) {
                    val charset = WebViewHtmlScriptInjector.parseCharset(contentType)
                    connection.inputStream.bufferedReader(charset).use { it.readText() }
                } else {
                    ""
                }
                FetchedHtmlDocument(
                    statusCode = code,
                    reasonPhrase = connection.responseMessage.orEmpty(),
                    contentType = contentType,
                    headers = headers,
                    body = body,
                )
            } catch (error: IOException) {
                Log.w(TAG, "Failed reading $url for script injection", error)
                null
            } finally {
                connection.disconnect()
            }
        }
    }
}

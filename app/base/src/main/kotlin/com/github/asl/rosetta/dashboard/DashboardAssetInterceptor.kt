package com.github.asl.rosetta.dashboard

import android.util.Log
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import androidx.core.net.toUri
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.grpcjsb.webview.AndroidWebViewGrpcJsbBridge
import com.github.asl.grpcjsb.webview.FetchedHtmlDocument
import com.github.asl.grpcjsb.webview.WebViewDocumentFetcher
import com.github.asl.grpcjsb.webview.WebViewOriginPolicy
import com.github.asl.rosetta.ui.theme.AppFonts
import java.io.ByteArrayInputStream
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.util.Locale

/**
 * Serves bundled fonts (`/__rosetta_fonts/`) and static SPA assets (`assets/webui/`) from the
 * APK, passes `/api/` requests through to the loopback backend, and supplies APK-backed HTML to
 * `grpcjsb` for WebView 74-105 script injection.
 */
internal class DashboardAssetInterceptor {
    data class MimeSpec(val mediaType: String, val encoding: String?)

    val documentFetcher = WebViewDocumentFetcher { url, _ ->
        val path = url.toUri().path.orEmpty()
        if (isApiPath(path)) return@WebViewDocumentFetcher null
        val rel = normalizeAssetPath(path) ?: return@WebViewDocumentFetcher null
        val assetPath = when {
            rel.isEmpty() -> INDEX_ASSET
            rel.endsWith(".html", ignoreCase = true) -> "$WEBUI_ASSET_PREFIX$rel"
            isAppAssetPath(rel) -> return@WebViewDocumentFetcher null
            else -> INDEX_ASSET
        }
        try {
            readHtmlDocument(assetPath)
        } catch (_: FileNotFoundException) {
            if (assetPath == INDEX_ASSET || isAppAssetPath(rel)) {
                null
            } else {
                readIndexDocument()
            }
        } catch (error: IOException) {
            Log.w(TAG, "Failed reading asset $assetPath for script injection", error)
            null
        }
    }

    fun intercept(
        request: WebResourceRequest,
        origin: String,
        originPolicy: WebViewOriginPolicy,
        grpcBridge: AndroidWebViewGrpcJsbBridge?,
    ): WebResourceResponse? {
        if (request.method != "GET" || !originPolicy.matches(request.url)) return null
        val rawPath = request.url.path.orEmpty()
        // 1. Bundled fonts served from libasl.erofs.fonts.so via ErofsArchive.
        interceptBundledFont(request.url.encodedPath, origin)?.let { return it }
        // 2. Backend API and WebSocket upgrades pass straight through to 127.0.0.1:<port>.
        if (isApiPath(rawPath)) return null
        // 3. Main-frame HTML document gets <head> bootstrap injection on WebView 74-105.
        if (request.isForMainFrame) {
            grpcBridge?.interceptRequest(request)?.let { return it }
        }
        // 4. Static SPA assets (and SPA fallback) served directly from APK assets/webui/.
        return interceptStaticAsset(rawPath)
    }

    private fun interceptBundledFont(encodedPath: String?, origin: String): WebResourceResponse? {
        if (encodedPath == null || !encodedPath.startsWith(FONT_URL_PREFIX)) return null
        val fileName = encodedPath.removePrefix(FONT_URL_PREFIX)
        val erofsPath = BUNDLED_FONT_FILES[fileName] ?: return null
        return try {
            val stream = AppFonts.openWebFontStream(erofsPath)
            WebResourceResponse(
                "font/ttf",
                null,
                200,
                "OK",
                mapOf(
                    "Cache-Control" to IMMUTABLE_CACHE_CONTROL,
                    "Access-Control-Allow-Origin" to origin,
                ),
                stream,
            )
        } catch (error: IOException) {
            Log.w(TAG, "Failed opening bundled font asset $fileName", error)
            null
        }
    }

    private fun interceptStaticAsset(rawPath: String): WebResourceResponse? {
        val rel = normalizeAssetPath(rawPath) ?: return notFoundResponse()
        val candidate = if (rel.isEmpty()) "index.html" else rel
        val assetPath = "$WEBUI_ASSET_PREFIX$candidate"
        return try {
            assetResponse(candidate, ProcessContext.openAsset(assetPath))
        } catch (_: FileNotFoundException) {
            if (isAppAssetPath(candidate)) notFoundResponse() else openSpaFallbackResponse()
        } catch (error: IOException) {
            Log.w(TAG, "Failed reading static webui asset $assetPath", error)
            null
        }
    }

    private fun openSpaFallbackResponse(): WebResourceResponse? = try {
        assetResponse("index.html", ProcessContext.openAsset(INDEX_ASSET))
    } catch (error: IOException) {
        Log.w(TAG, "Failed reading SPA fallback $INDEX_ASSET", error)
        null
    }

    private fun readIndexDocument(): FetchedHtmlDocument? = try {
        readHtmlDocument(INDEX_ASSET)
    } catch (error: IOException) {
        Log.w(TAG, "Failed reading $INDEX_ASSET for script injection", error)
        null
    }

    private fun readHtmlDocument(assetPath: String): FetchedHtmlDocument {
        val html = ProcessContext.openAsset(assetPath).bufferedReader(Charsets.UTF_8).use {
            it.readText()
        }
        return FetchedHtmlDocument(
            statusCode = 200,
            reasonPhrase = "OK",
            contentType = "text/html; charset=utf-8",
            headers = emptyMap(),
            body = html,
        )
    }

    private fun assetResponse(relPath: String, stream: InputStream): WebResourceResponse {
        val mime = mimeSpecFor(relPath)
        val cacheControl = if (relPath.startsWith(IMMUTABLE_PREFIX)) {
            IMMUTABLE_CACHE_CONTROL
        } else {
            "no-cache"
        }
        return WebResourceResponse(
            mime.mediaType,
            mime.encoding,
            200,
            "OK",
            mapOf("Cache-Control" to cacheControl),
            stream,
        )
    }

    private fun notFoundResponse(): WebResourceResponse = WebResourceResponse(
        "text/plain",
        "UTF-8",
        404,
        "Not Found",
        mapOf("Cache-Control" to "no-store"),
        ByteArrayInputStream(ByteArray(0)),
    )

    internal companion object {
        const val TAG = "DashboardAssets"
        const val WEBUI_ASSET_PREFIX = "webui/"
        const val INDEX_ASSET = "webui/index.html"
        const val IMMUTABLE_PREFIX = "_app/immutable/"
        const val IMMUTABLE_CACHE_CONTROL = "public, max-age=31536000, immutable"
        const val FONT_URL_PREFIX = "/__rosetta_fonts/"
        val OCTET_STREAM_MIME = MimeSpec("application/octet-stream", null)

        val MIME_TYPES = mapOf(
            "js" to MimeSpec("text/javascript", "UTF-8"),
            "mjs" to MimeSpec("text/javascript", "UTF-8"),
            "css" to MimeSpec("text/css", "UTF-8"),
            "html" to MimeSpec("text/html", "UTF-8"),
            "json" to MimeSpec("application/json", "UTF-8"),
            "webmanifest" to MimeSpec("application/json", "UTF-8"),
            "svg" to MimeSpec("image/svg+xml", "UTF-8"),
            "wasm" to MimeSpec("application/wasm", null),
            "woff2" to MimeSpec("font/woff2", null),
            "ttf" to MimeSpec("font/ttf", null),
            "txt" to MimeSpec("text/plain", "UTF-8"),
            "webp" to MimeSpec("image/webp", null),
            "avif" to MimeSpec("image/avif", null),
            "png" to MimeSpec("image/png", null),
            "ico" to MimeSpec("image/x-icon", null),
        )

        val BUNDLED_FONT_FILES = mapOf(
            "HarmonyOS_Sans_SC_Regular.ttf" to "harmonyos-sans/HarmonyOS_Sans_SC_Regular.ttf",
            "HarmonyOS_Sans_SC_Medium.ttf" to "harmonyos-sans/HarmonyOS_Sans_SC_Medium.ttf",
            "HarmonyOS_Sans_SC_Bold.ttf" to "harmonyos-sans/HarmonyOS_Sans_SC_Bold.ttf",
            "HarmonyOS_Sans_Regular_Italic.ttf" to
                "harmonyos-sans/HarmonyOS_Sans_Regular_Italic.ttf",
            "HarmonyOS_Sans_Medium_Italic.ttf" to
                "harmonyos-sans/HarmonyOS_Sans_Medium_Italic.ttf",
            "HarmonyOS_Sans_Bold_Italic.ttf" to "harmonyos-sans/HarmonyOS_Sans_Bold_Italic.ttf",
            "JetBrainsMono-Variable.ttf" to "jetbrains-mono/JetBrainsMono-Variable.ttf",
        )

        fun normalizeAssetPath(rawPath: String): String? {
            if ('\u0000' in rawPath) return null
            val trimmed = rawPath.removePrefix("/")
            if (trimmed.isEmpty()) return ""
            for (segment in trimmed.split('/')) {
                if (segment == "." || segment == "..") return null
            }
            return trimmed.trimEnd('/')
        }

        fun isApiPath(path: String): Boolean = path == "/api" || path.startsWith("/api/")

        fun isAppAssetPath(rel: String): Boolean = rel == "_app" || rel.startsWith("_app/")

        fun mimeSpecFor(relPath: String): MimeSpec {
            val ext = relPath.substringAfterLast('.', missingDelimiterValue = "")
                .lowercase(Locale.ROOT)
            return MIME_TYPES[ext] ?: OCTET_STREAM_MIME
        }
    }
}

package com.github.asl.rosetta.dashboard

import android.net.Uri
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import com.github.asl.grpcjsb.GrpcJsbServer
import com.github.asl.grpcjsb.webview.AndroidWebViewGrpcJsbBridge
import com.github.asl.grpcjsb.webview.WebViewOriginPolicy

/** Owns the active origin policy, static/font interceptor, and `grpcjsb` bridge for a [WebView]. */
internal class DashboardOriginBridge(private val cookieManager: CookieManager) {
    private val assetInterceptor = DashboardAssetInterceptor()
    private var grpcBridge: AndroidWebViewGrpcJsbBridge? = null
    private var grpcBridgeOrigin: String? = null
    private var activeOrigin: String? = null
    private var activeOriginPolicy: WebViewOriginPolicy? = null

    fun setOrigin(origin: String) {
        activeOrigin = origin
        activeOriginPolicy = WebViewOriginPolicy.of(origin)
    }

    fun attachIfOriginSet(target: WebView, server: GrpcJsbServer?) {
        val origin = activeOrigin ?: return
        ensureForOrigin(target, origin, server)
    }

    fun ensureForOrigin(target: WebView, origin: String, server: GrpcJsbServer?) {
        if (grpcBridge != null && grpcBridgeOrigin == origin) {
            grpcBridge?.setServer(server)
            return
        }
        close()
        val policy = activeOriginPolicy ?: WebViewOriginPolicy.of(origin).also {
            activeOriginPolicy = it
        }
        grpcBridge = AndroidWebViewGrpcJsbBridge.builder(target)
            .allowedOrigins(policy)
            .server(server)
            .cookieManager(cookieManager)
            .documentFetcher(assetInterceptor.documentFetcher)
            .attach()
        grpcBridgeOrigin = origin
    }

    fun onPageStarted(view: WebView) {
        grpcBridge?.onPageStarted(view)
    }

    fun intercept(request: WebResourceRequest): WebResourceResponse? {
        val origin = activeOrigin ?: return null
        val policy = activeOriginPolicy ?: return null
        return assetInterceptor.intercept(request, origin, policy, grpcBridge)
    }

    fun matchesOrigin(uri: Uri): Boolean = activeOriginPolicy?.matches(uri) == true

    fun close() {
        grpcBridge?.close()
        grpcBridge = null
        grpcBridgeOrigin = null
    }
}

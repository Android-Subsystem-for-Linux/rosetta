package com.github.asl.rosetta.dashboard

import android.os.Handler
import android.util.Log
import android.webkit.WebView
import android.webkit.WebViewRenderProcess
import android.webkit.WebViewRenderProcessClient

/** Terminates a persistently unresponsive dashboard renderer once it stays wedged while visible. */
internal class DashboardRendererWatchdog(
    private val handler: Handler,
    private val terminateMs: Long,
    private val isCurrentView: (WebView) -> Boolean,
    private val shouldWatch: () -> Boolean,
    private val describeStage: () -> String,
) : WebViewRenderProcessClient() {
    private var pending: Runnable? = null

    override fun onRenderProcessUnresponsive(target: WebView, renderer: WebViewRenderProcess?) {
        if (!isCurrentView(target)) return
        Log.w(TAG, "Dashboard renderer unresponsive (stage=${describeStage()})")
        if (!shouldWatch() || renderer == null || pending != null) return
        val terminate = Runnable {
            pending = null
            if (isCurrentView(target) && shouldWatch()) {
                Log.w(TAG, "Terminating unresponsive dashboard renderer for recovery")
                renderer.terminate()
            }
        }
        pending = terminate
        handler.postDelayed(terminate, terminateMs)
    }

    override fun onRenderProcessResponsive(target: WebView, renderer: WebViewRenderProcess?) {
        if (!isCurrentView(target)) return
        cancel()
        Log.i(TAG, "Dashboard renderer responsive again")
    }

    fun cancel() {
        pending?.let(handler::removeCallbacks)
        pending = null
    }

    private companion object {
        const val TAG = "DashboardBrowser"
    }
}

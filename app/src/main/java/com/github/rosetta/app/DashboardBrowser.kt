package com.github.rosetta.app

import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.util.Log
import android.view.View
import android.view.ViewGroup
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.ComponentActivity
import androidx.core.net.toUri
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.IOException

/**
 * Hosts the dashboard in a WebView. Each opened document gets a new view, and so does a page
 * restored after its renderer died: a WebView that lost its renderer cannot be used again.
 */
internal class DashboardBrowser(
    private val activity: ComponentActivity,
    private val container: ViewGroup,
    private val onBackStack: (canGoBack: Boolean) -> Unit,
    private val onFailed: (Exception) -> Unit,
) : WebViewClient(),
    DefaultLifecycleObserver {
    private val prompts = DashboardPrompts(activity)
    private val script by lazy {
        activity.assets.open(SCRIPT_ASSET).bufferedReader().use { it.readText() }
    }
    private val origin = ArcaneBootstrap.ARCANE_ORIGIN.toUri()
    private var view: WebView? = null
    private var bridge: DashboardBridge? = null
    private var state: Bundle? = null
    private var stage = Stage.Blank
    private var restorePending = false

    /** Whether the page takes focus and is exposed to accessibility; not while it is covered. */
    var interactive = false
        set(value) {
            field = value
            view?.let(::expose)
        }

    /** [Blank] is a view with no document yet, [Loading] a requested document that has not shown. */
    private enum class Stage { Blank, Loading, Showing }

    init {
        activity.lifecycle.addObserver(this)
    }

    /** Opens a fresh view; the page loads with [load]. */
    fun prepare() {
        bridge = null
        state = null
        restorePending = false
        replaceView()
        onBackStack(false)
    }

    fun load(url: String, page: DashboardBridge) {
        val current = view ?: replaceView()
        restorePending = false
        bridge = page
        stage = Stage.Loading
        current.loadUrl(url)
    }

    /** Between a reclaimed renderer and its restore there is no view, and nothing to go back in. */
    fun goBack() {
        view?.goBack()
    }

    fun focus() {
        view?.requestFocus()
    }

    fun save(name: String, data: ByteArray) = prompts.save(name, data)

    fun close() {
        activity.lifecycle.removeObserver(this)
        bridge = null
        discardView()
    }

    // SetJavaScriptEnabled: the dashboard is a JavaScript app on the local origin.
    // RequiresFeature: both features are checked below; Lint only follows the first operand.
    @SuppressLint("SetJavaScriptEnabled", "RequiresFeature")
    private fun replaceView(): WebView {
        discardView()
        if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER) &&
            WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)
        ) {
            val next = WebView(activity)
            next.setBackgroundColor(activity.getColor(R.color.dashboard_page))
            next.settings.javaScriptEnabled = true
            next.settings.domStorageEnabled = true
            next.webViewClient = this
            next.webChromeClient = prompts
            next.setDownloadListener(prompts)
            val origins = setOf(ArcaneBootstrap.ARCANE_ORIGIN)
            WebViewCompat.addWebMessageListener(next, BRIDGE_NAME, origins, ::onBridgeMessage)
            WebViewCompat.addDocumentStartJavaScript(next, script, origins)
            expose(next)
            container.addView(next, 0)
            view = next
            stage = Stage.Blank
            return next
        }
        val provider = WebViewCompat.getCurrentWebViewPackage(activity)
        error(
            "WebView ${provider?.packageName} ${provider?.versionName} lacks " +
                "WEB_MESSAGE_LISTENER or DOCUMENT_START_SCRIPT",
        )
    }

    /** Each view listens from its creation; messages go to the bridge of the page it loads. */
    private fun onBridgeMessage(
        from: WebView,
        message: WebMessageCompat,
        sourceOrigin: Uri,
        isMainFrame: Boolean,
        reply: JavaScriptReplyProxy,
    ) = bridge?.onPostMessage(from, message, sourceOrigin, isMainFrame, reply)

    private fun discardView() {
        val old = view ?: return
        view = null
        container.removeView(old)
        old.destroy()
    }

    private fun expose(target: WebView) {
        target.importantForAccessibility = if (interactive) {
            View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
        } else {
            View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
        target.isFocusable = interactive
        target.isFocusableInTouchMode = interactive
    }

    /**
     * A dead view cannot be asked for its history, so it is saved at each entry. The page and its
     * routes are the only things that change it.
     */
    override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) {
        onBackStack(view.canGoBack())
        state = Bundle().also(view::saveState)
    }

    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
        val uri = request.url
        if (uri.scheme == origin.scheme && uri.host == origin.host && uri.port == origin.port) {
            return false
        }
        if (uri.scheme != "http" && uri.scheme != "https") return false
        try {
            activity.startActivity(Intent(Intent.ACTION_VIEW, uri))
        } catch (error: ActivityNotFoundException) {
            Log.w(TAG, "No application can open $uri", error)
        }
        return true
    }

    override fun onReceivedError(
        view: WebView,
        request: WebResourceRequest,
        error: WebResourceError,
    ) {
        if (request.isForMainFrame) {
            onFailed(IOException("${request.url}: error ${error.errorCode} ${error.description}"))
        }
    }

    override fun onReceivedHttpError(
        view: WebView,
        request: WebResourceRequest,
        errorResponse: WebResourceResponse,
    ) {
        if (request.isForMainFrame) {
            onFailed(
                IOException(
                    "${request.url}: HTTP ${errorResponse.statusCode} ${errorResponse.reasonPhrase}",
                ),
            )
        }
    }

    override fun onPageCommitVisible(view: WebView, url: String?) {
        if (stage == Stage.Loading) stage = Stage.Showing
    }

    /**
     * Android reclaiming the renderer is expected; a crash is a failure. A page the user was
     * looking at is restored from its last state in a new view. One that dies before it showed is
     * a failure, so a page that keeps dying is not reloaded in a loop.
     */
    override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
        discardView()
        when {
            stage == Stage.Blank -> Unit

            detail.didCrash() -> onFailed(IOException("The dashboard renderer crashed"))

            stage == Stage.Loading -> onFailed(IOException("The dashboard renderer exited"))

            // Open the new view once WebView is done dispatching the death.
            activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED) ->
                container.post { restore() }

            else -> restorePending = true
        }
        return true
    }

    private fun restore() {
        restorePending = false
        // A browser closed after the death was posted has no page to restore into.
        if (bridge == null) return
        val saved = state ?: return onFailed(
            IOException("The dashboard renderer exited before its page was recorded"),
        )
        val next = replaceView()
        stage = Stage.Loading
        next.restoreState(saved)
    }

    override fun onStart(owner: LifecycleOwner) {
        if (restorePending) restore()
    }

    private companion object {
        const val TAG = "DashboardBrowser"
        const val BRIDGE_NAME = "rosettaBridge"
        const val SCRIPT_ASSET = "bridge.js"
    }
}

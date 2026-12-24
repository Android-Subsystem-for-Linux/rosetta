package com.github.asl.rosetta.dashboard

import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.MutableContextWrapper
import android.content.pm.ApplicationInfo
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Rect
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.PixelCopy
import android.view.View
import android.view.ViewGroup
import android.view.Window
import android.view.accessibility.AccessibilityEvent
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.webkit.WebViewRenderProcess
import android.webkit.WebViewRenderProcessClient
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.unit.IntSize
import androidx.core.graphics.createBitmap
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.webkit.WebSettingsCompat
import androidx.webkit.WebViewFeature
import com.github.asl.grpcjsb.webview.AndroidWebViewGrpcJsbBridge
import com.github.asl.grpcjsb.webview.FetchedHtmlDocument
import com.github.asl.grpcjsb.webview.WebViewDocumentFetcher
import com.github.asl.rosetta.R
import com.github.asl.rosetta.arcane.ArcaneBootstrap
import com.github.asl.rosetta.ui.theme.AppFonts
import com.github.asl.rosetta.ui.theme.RosettaTheme
import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.OkHttpClient
import okhttp3.Request

/**
 * Process-scoped WebView host: prewarms and owns the active [WebView] across `MainActivity`
 * lifecycles while observing [surfaceState] from [DashboardHost] as the single source of truth.
 *
 * Adapts the JS bridge across three WebView capability tiers down to stock Android 10 (API 29,
 * Chromium 74): `WEB_MESSAGE_LISTENER` + `DOCUMENT_START_SCRIPT` (106+), `WEB_MESSAGE_LISTENER`
 * + HTML `<head>` injection (82–105), and `@JavascriptInterface` + HTML `<head>` injection (74–81).
 */
class DashboardBrowser(
    context: Context,
    scope: CoroutineScope,
    httpClient: OkHttpClient,
    private val surfaceState: StateFlow<DashboardHost.BrowserSurfaceState>,
    private val containerProvider: () -> FrameLayout?,
    private val onBackStack: (canGoBack: Boolean) -> Unit,
    private val onFailed: (Exception) -> Unit,
    private val onRestoring: () -> Unit,
    private val onPainted: () -> Unit,
) : WebViewClient(),
    DefaultLifecycleObserver {
    /** Activity-bound delegates attached while `MainActivity` is alive. */
    class ActivityHost(val activity: ComponentActivity, val prompts: DashboardPrompts)

    /** Applies pause/resume transitions idempotently per [WebView] instance. */
    internal class PauseApplier {
        private var pausedView: WebView? = null
        private var timersPaused: Boolean = false

        val isViewPaused: Boolean
            get() = pausedView != null

        fun apply(paused: Boolean, target: WebView?) {
            if (target == null) {
                val previous = pausedView
                pausedView = null
                if (timersPaused && previous != null) {
                    timersPaused = false
                    previous.resumeTimers()
                }
                return
            }
            if (paused) {
                if (pausedView === target) return
                pausedView = target
                target.onPause()
                if (!timersPaused) {
                    timersPaused = true
                    target.pauseTimers()
                }
            } else {
                if (pausedView === target) {
                    pausedView = null
                    if (timersPaused) {
                        timersPaused = false
                        target.resumeTimers()
                    }
                    target.onResume()
                } else if (timersPaused) {
                    timersPaused = false
                    target.resumeTimers()
                }
            }
        }

        fun clear(target: WebView) {
            if (pausedView === target) {
                pausedView = null
                if (timersPaused) {
                    timersPaused = false
                    target.resumeTimers()
                }
            }
        }
    }

    private data class ConfigFingerprint(
        val nightMode: Int,
        val densityDpi: Int,
        val fontScale: Float,
        val orientation: Int,
        val screenWidthDp: Int,
        val screenHeightDp: Int,
    ) {
        companion object {
            fun from(config: Configuration) = ConfigFingerprint(
                nightMode = config.uiMode and Configuration.UI_MODE_NIGHT_MASK,
                densityDpi = config.densityDpi,
                fontScale = config.fontScale,
                orientation = config.orientation,
                screenWidthDp = config.screenWidthDp,
                screenHeightDp = config.screenHeightDp,
            )
        }
    }

    private val appContext = context.applicationContext
    val cookieManager: CookieManager = CookieManager.getInstance()

    private val mainHandler = Handler(Looper.getMainLooper())
    private val documentHttpClient = httpClient.newBuilder()
        .followRedirects(false)
        .connectTimeout(INTERCEPT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        .readTimeout(INTERCEPT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        .build()
    private val documentFetcher = WebViewDocumentFetcher { url, headers ->
        val reqBuilder = try {
            Request.Builder().url(url).get()
        } catch (error: IllegalArgumentException) {
            Log.w(TAG, "Failed opening $url for script injection", error)
            return@WebViewDocumentFetcher null
        }
        for ((name, value) in headers) {
            reqBuilder.header(name, value)
        }
        try {
            documentHttpClient.newCall(reqBuilder.build()).execute().use { response ->
                FetchedHtmlDocument(
                    statusCode = response.code,
                    reasonPhrase = response.message,
                    contentType = response.header("Content-Type").orEmpty(),
                    headers = response.headers.toMultimap(),
                    body = response.body.string(),
                )
            }
        } catch (error: IOException) {
            Log.w(TAG, "Failed reading $url for script injection", error)
            null
        }
    }
    private val pauseApplier = PauseApplier()

    private var host: ActivityHost? = null
    private var view: WebView? = null
    private var viewContext: MutableContextWrapper? = null
    private var bridge: DashboardBridge? = null
    private var grpcBridge: AndroidWebViewGrpcJsbBridge? = null
    private var state: Bundle? = null
    private var stateDirty = false
    private var lastUrl: String? = null
    private var stage = Stage.Blank
    private var restorePending = false
    private var loadGeneration = 0L
    private var visualStateRequest = 0L
    private var readyVisualStateRequest = 0L
    private var unresponsiveWatchdog: Runnable? = null
    private var lastConfig: ConfigFingerprint? = null
    private val saveStateRunnable = Runnable { flushPendingStateSave() }

    private val renderProcessClient = object : WebViewRenderProcessClient() {
        override fun onRenderProcessUnresponsive(
            target: WebView,
            renderer: WebViewRenderProcess?,
        ) {
            if (target !== view) return
            Log.w(TAG, "Dashboard renderer unresponsive (stage=$stage)")
            if (surfaceState.value.paused || stage != Stage.Showing || renderer == null ||
                unresponsiveWatchdog != null
            ) {
                return
            }
            val terminate = Runnable {
                unresponsiveWatchdog = null
                if (target === view && stage == Stage.Showing && !surfaceState.value.paused) {
                    Log.w(TAG, "Terminating unresponsive dashboard renderer for recovery")
                    renderer.terminate()
                }
            }
            unresponsiveWatchdog = terminate
            mainHandler.postDelayed(terminate, UNRESPONSIVE_TERMINATE_MS)
        }

        override fun onRenderProcessResponsive(target: WebView, renderer: WebViewRenderProcess?) {
            if (target !== view) return
            cancelUnresponsiveWatchdog()
            Log.i(TAG, "Dashboard renderer responsive again")
        }
    }

    private val layoutListener = View.OnLayoutChangeListener { _, left, _, right, _, _, _, _, _ ->
        if (right > left) bridge?.onViewportReady()
    }

    /** [Blank] is a prewarmed view with no document, [Loading] a requested document not yet painted. */
    private enum class Stage { Blank, Loading, Showing }

    val isShowing: Boolean
        get() = stage == Stage.Showing

    val hasRestorePending: Boolean
        get() = restorePending

    init {
        if (appContext.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            WebView.setWebContentsDebuggingEnabled(true)
        }
        cookieManager.setAcceptCookie(true)
        replaceView()
        scope.launch {
            surfaceState.collect { next ->
                view?.let { applySurfaceState(it, next) }
            }
        }
    }

    /** Binds `MainActivity` context and delegates without disturbing the running [WebView]. */
    fun attachActivity(next: ActivityHost) {
        host?.let { detachActivity(it.activity) }
        host = next
        next.activity.lifecycle.addObserver(this)
        viewContext?.baseContext = next.activity
        val config = next.activity.resources.configuration
        view?.let { current ->
            current.webChromeClient = next.prompts
            current.setDownloadListener(next.prompts)
            applyConfiguration(current, config)
            applyBackgroundColor(current, surfaceState.value)
        }
        if (restorePending &&
            next.activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        ) {
            restore(loadGeneration)
        }
    }

    /** Propagates runtime configuration updates (DPI, font scale, orientation, theme) to WebView. */
    fun onConfigurationChanged(config: Configuration) {
        view?.let { applyConfiguration(it, config) }
    }

    private fun applyConfiguration(target: WebView, config: Configuration) {
        val next = ConfigFingerprint.from(config)
        if (next == lastConfig) return
        val densityChanged = lastConfig != null && lastConfig?.densityDpi != next.densityDpi
        lastConfig = next
        if (densityChanged && stage != Stage.Blank) {
            recreateForDensityChange(target)
            return
        }
        target.dispatchConfigurationChanged(config)
    }

    private fun recreateForDensityChange(current: WebView) {
        cancelPendingStateSave()
        val currentUrl = current.url?.takeIf { it.isNotBlank() } ?: lastUrl
        val saved = Bundle().also(current::saveState)
        state = saved
        if (saved.isEmpty && currentUrl.isNullOrBlank()) {
            replaceView()
            return
        }
        recreateAndRestore(
            saved = saved,
            fallbackUrl = currentUrl,
            failureMessage = "Failed to restore dashboard WebView after density change",
        )
    }

    /** Detaches `MainActivity` references and resets the wrapper context while keeping the page. */
    fun detachActivity(activity: ComponentActivity) {
        val current = host ?: return
        if (current.activity !== activity) return
        activity.lifecycle.removeObserver(this)
        current.prompts.cancelPending()
        view?.let { active ->
            active.webChromeClient = null
            active.setDownloadListener(null)
        }
        viewContext?.baseContext = appContext
        host = null
    }

    /** Mounts the active [WebView] inside [container]. */
    fun mountInto(container: FrameLayout) {
        val current = view ?: return
        if (current.parent === container) return
        (current.parent as? ViewGroup)?.removeView(current)
        container.addView(
            current,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )
        if (current.width > 0) bridge?.onViewportReady()
    }

    /** Removes the active [WebView] from [container] when the host container detaches. */
    fun unmountFrom(container: FrameLayout) {
        val current = view ?: return
        if (current.parent === container) {
            container.removeView(current)
        }
    }

    fun viewportSize(): IntSize = view?.let { IntSize(it.width, it.height) } ?: IntSize.Zero

    fun postVisualStateCallback(onComplete: () -> Unit) {
        val current = view ?: return
        current.postVisualStateCallback(
            0,
            object : WebView.VisualStateCallback() {
                override fun onComplete(requestId: Long) = onComplete()
            },
        )
    }

    /** Waits until Chromium commits and activates a compositor frame for the attached [WebView]. */
    suspend fun awaitVisualStateReady(timeoutMs: Long) {
        val current = view ?: return
        if (!current.isAttachedToWindow) return
        val requestId = ++readyVisualStateRequest
        withTimeoutOrNull(timeoutMs.milliseconds) {
            suspendCancellableCoroutine { cont ->
                current.postVisualStateCallback(
                    requestId,
                    object : WebView.VisualStateCallback() {
                        override fun onComplete(id: Long) {
                            if (cont.isActive) cont.resume(Unit)
                        }
                    },
                )
            }
        }
    }

    /**
     * Captures the currently attached [WebView]'s rendered surface via [PixelCopy] into an
     * `ARGB_8888` bitmap and invokes [onResult] on the main thread (or with `null` if unavailable).
     */
    fun capturePixels(window: Window, onResult: (Bitmap?) -> Unit) {
        val current = view ?: return onResult(null)
        val width = current.width
        val height = current.height
        if (!current.isAttachedToWindow || width <= 0 || height <= 0) {
            onResult(null)
            return
        }
        val location = IntArray(2)
        current.getLocationInWindow(location)
        val sourceRect = Rect(location[0], location[1], location[0] + width, location[1] + height)
        val bitmap = createBitmap(width, height, Bitmap.Config.ARGB_8888)
        try {
            PixelCopy.request(
                window,
                sourceRect,
                bitmap,
                { result ->
                    if (result == PixelCopy.SUCCESS) {
                        onResult(bitmap)
                    } else {
                        bitmap.recycle()
                        Log.w(TAG, "PixelCopy failed with status $result")
                        onResult(null)
                    }
                },
                mainHandler,
            )
        } catch (error: IllegalArgumentException) {
            bitmap.recycle()
            Log.w(TAG, "PixelCopy could not read window surface", error)
            onResult(null)
        }
    }

    fun focusForAccessibility() {
        if (surfaceState.value.interactive) {
            view?.requestFocus()
        }
    }

    /**
     * Loads [url] with [page]. Reuses the prewarmed blank view on initial startup; pass
     * [freshSession] = true on retry to discard prior history/state.
     */
    fun load(url: String, page: DashboardBridge, freshSession: Boolean = false) {
        loadGeneration++
        restorePending = false
        cancelPendingStateSave()
        state = null
        lastUrl = url
        onBackStack(false)
        val current = if (freshSession) replaceView() else (view ?: replaceView())
        bridge = page
        grpcBridge?.setServer(page.server)
        stage = Stage.Loading
        current.loadUrl(url)
    }

    fun goBack() {
        view?.goBack()
    }

    private fun replaceView(): WebView {
        discardView()
        val wrapper = MutableContextWrapper(host?.activity ?: appContext)
        lastConfig = ConfigFingerprint.from(wrapper.resources.configuration)
        val next = WebView(wrapper)
        configureView(next)
        installBridge(next)
        next.addOnLayoutChangeListener(layoutListener)
        viewContext = wrapper
        view = next
        stage = Stage.Blank
        applySurfaceState(next, surfaceState.value)
        containerProvider()?.let(::mountInto)
        return next
    }

    // SetJavaScriptEnabled: the dashboard is a local JavaScript SPA on 127.0.0.1.
    @SuppressLint("SetJavaScriptEnabled")
    private fun configureView(target: WebView) {
        applyBackgroundColor(target, surfaceState.value)
        target.settings.javaScriptEnabled = true
        target.settings.domStorageEnabled = true
        target.settings.allowFileAccess = false
        target.settings.allowContentAccess = false
        // Disable Chromium's heuristic TextAutosizer and lock internal textZoom so every rem value
        // scales proportionally and predictably via CSS --rosetta-font-scale from DashboardViewport.
        target.settings.layoutAlgorithm = WebSettings.LayoutAlgorithm.NORMAL
        target.settings.textZoom = 100
        disableAutoDarkening(target.settings)
        target.webViewClient = this
        target.setWebViewRenderProcessClient(renderProcessClient)
        host?.prompts?.let { prompts ->
            target.webChromeClient = prompts
            target.setDownloadListener(prompts)
        }
    }

    // API 29-32 WebView (< 105) uses ForceDark APIs before ALGORITHMIC_DARKENING existed.
    @Suppress("DEPRECATION")
    private fun disableAutoDarkening(settings: WebSettings) {
        if (WebViewFeature.isFeatureSupported(WebViewFeature.ALGORITHMIC_DARKENING)) {
            WebSettingsCompat.setAlgorithmicDarkeningAllowed(settings, false)
        } else if (WebViewFeature.isFeatureSupported(WebViewFeature.FORCE_DARK)) {
            if (WebViewFeature.isFeatureSupported(WebViewFeature.FORCE_DARK_STRATEGY)) {
                // Propagate prefers-color-scheme: dark to the web UI without algorithmic inversion.
                WebSettingsCompat.setForceDarkStrategy(
                    settings,
                    WebSettingsCompat.DARK_STRATEGY_WEB_THEME_DARKENING_ONLY,
                )
                WebSettingsCompat.setForceDark(settings, WebSettingsCompat.FORCE_DARK_AUTO)
            } else {
                WebSettingsCompat.setForceDark(settings, WebSettingsCompat.FORCE_DARK_OFF)
            }
        }
    }

    private fun installBridge(target: WebView) {
        grpcBridge = AndroidWebViewGrpcJsbBridge.builder(target)
            .allowedOrigins(ArcaneBootstrap.ARCANE_ORIGIN)
            .server(bridge?.server)
            .addDocumentStartAsset(SHELL_SCRIPT_ASSET)
            .cookieManager(cookieManager)
            .documentFetcher(documentFetcher)
            .attach()
    }

    private fun discardView() {
        cancelPendingStateSave()
        grpcBridge?.close()
        grpcBridge = null
        val old = view ?: return
        view = null
        viewContext?.baseContext = appContext
        viewContext = null
        pauseApplier.clear(old)
        detachAndDestroy(old)
    }

    private fun cancelUnresponsiveWatchdog() {
        unresponsiveWatchdog?.let(mainHandler::removeCallbacks)
        unresponsiveWatchdog = null
    }

    private fun detachAndDestroy(target: WebView) {
        cancelUnresponsiveWatchdog()
        target.removeOnLayoutChangeListener(layoutListener)
        target.setWebViewRenderProcessClient(null)
        target.webChromeClient = null
        target.setDownloadListener(null)
        (target.parent as? ViewGroup)?.removeView(target)
        target.destroy()
    }

    private fun applySurfaceState(target: WebView, state: DashboardHost.BrowserSurfaceState) {
        applyBackgroundColor(target, state)
        applyInteractive(target, state.interactive)
        if (state.paused) {
            cancelUnresponsiveWatchdog()
            flushPendingStateSave()
        }
        pauseApplier.apply(state.paused, target)
    }

    private fun applyBackgroundColor(target: WebView, state: DashboardHost.BrowserSurfaceState) {
        val color = if (state.schemeKnown) {
            RosettaTheme.tokensFor(state.dark, state.oled).page.toArgb()
        } else {
            (host?.activity ?: appContext).getColor(R.color.dashboard_page)
        }
        target.setBackgroundColor(color)
    }

    private fun applyInteractive(target: WebView, interactive: Boolean) {
        val importance = if (interactive) {
            View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
        } else {
            View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
        val changed = target.isFocusable != interactive ||
            target.importantForAccessibility != importance
        if (!changed) return
        target.importantForAccessibility = importance
        target.isFocusable = interactive
        target.isFocusableInTouchMode = interactive
        if (interactive && target.isAttachedToWindow) {
            target.sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
        }
    }

    override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
        grpcBridge?.onPageStarted(view)
    }

    override fun shouldInterceptRequest(
        view: WebView,
        request: WebResourceRequest,
    ): WebResourceResponse? {
        if (request.method == "GET" && ArcaneBootstrap.isSameOrigin(request.url)) {
            interceptBundledFont(request.url.encodedPath)?.let { return it }
        }
        return grpcBridge?.interceptRequest(request)
    }

    private fun interceptBundledFont(encodedPath: String?): WebResourceResponse? {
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
                    "Cache-Control" to "public, max-age=31536000, immutable",
                    "Access-Control-Allow-Origin" to ArcaneBootstrap.ARCANE_ORIGIN,
                ),
                stream,
            )
        } catch (error: IOException) {
            Log.w(TAG, "Failed opening bundled font asset $fileName", error)
            null
        }
    }

    /**
     * A dead WebView cannot be asked for its history; invalidate any stale bundle immediately so
     * [lastUrl] stays authoritative, and debounce [WebView.saveState] until navigation settles
     * (or flush immediately on [onStop] / pause) to keep SPA transitions off the main-thread path.
     */
    override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) {
        if (view !== this.view || stage == Stage.Blank) return
        if (!url.isNullOrBlank()) lastUrl = url
        onBackStack(view.canGoBack())
        state = null
        stateDirty = true
        scheduleStateSave()
    }

    private fun scheduleStateSave() {
        mainHandler.removeCallbacks(saveStateRunnable)
        if (stateDirty && stage == Stage.Showing && view != null) {
            mainHandler.postDelayed(saveStateRunnable, SAVE_STATE_DEBOUNCE_MS)
        }
    }

    private fun cancelPendingStateSave() {
        mainHandler.removeCallbacks(saveStateRunnable)
        stateDirty = false
    }

    private fun flushPendingStateSave() {
        mainHandler.removeCallbacks(saveStateRunnable)
        if (!stateDirty || stage != Stage.Showing) return
        val current = view ?: return
        stateDirty = false
        state = Bundle().also(current::saveState)
    }

    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
        val uri = request.url
        if (ArcaneBootstrap.isSameOrigin(uri)) return false
        if (uri.scheme != "http" && uri.scheme != "https") return true
        try {
            host?.activity?.startActivity(Intent(Intent.ACTION_VIEW, uri))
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
        if (view === this.view && request.isForMainFrame) {
            onFailed(IOException("${request.url}: error ${error.errorCode} ${error.description}"))
        }
    }

    override fun onReceivedHttpError(
        view: WebView,
        request: WebResourceRequest,
        errorResponse: WebResourceResponse,
    ) {
        if (view === this.view && request.isForMainFrame) {
            onFailed(
                IOException(
                    "${request.url}: HTTP ${errorResponse.statusCode} ${errorResponse.reasonPhrase}",
                ),
            )
        }
    }

    override fun onPageCommitVisible(view: WebView, url: String?) {
        if (view !== this.view || stage != Stage.Loading) return
        val requestId = ++visualStateRequest
        view.postVisualStateCallback(
            requestId,
            object : WebView.VisualStateCallback() {
                override fun onComplete(id: Long) {
                    if (id != visualStateRequest || view !== this@DashboardBrowser.view ||
                        stage != Stage.Loading
                    ) {
                        return
                    }
                    stage = Stage.Showing
                    onPainted()
                    scheduleStateSave()
                }
            },
        )
    }

    /**
     * Android reclaiming the renderer in the background is expected; a crash is a failure.
     * A showing page is restored in a fresh WebView; a page that dies before painting fails so
     * it never enters a reload loop.
     */
    override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
        if (view !== this.view) {
            detachAndDestroy(view)
            return true
        }
        val previousStage = stage
        discardView()
        when {
            previousStage == Stage.Blank -> Unit
            detail.didCrash() -> onFailed(IOException("The dashboard renderer crashed"))
            previousStage == Stage.Loading -> onFailed(IOException("The dashboard renderer exited"))
            else -> scheduleRestore()
        }
        return true
    }

    private fun scheduleRestore() {
        val generation = loadGeneration
        val active = host
        if (active != null &&
            active.activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        ) {
            // Open the replacement view once WebView finishes dispatching the death callback.
            mainHandler.post { restore(generation) }
        } else {
            restorePending = true
        }
    }

    private fun restore(expectedGeneration: Long) {
        if (expectedGeneration != loadGeneration) return
        restorePending = false
        if (bridge == null) return
        val saved = state
        val fallbackUrl = lastUrl
        if (saved == null && fallbackUrl.isNullOrBlank()) {
            onFailed(IOException("The dashboard renderer exited before its page was recorded"))
            return
        }
        recreateAndRestore(
            saved = saved,
            fallbackUrl = fallbackUrl,
            failureMessage = "Failed to restore dashboard WebView state",
        )
    }

    private fun recreateAndRestore(saved: Bundle?, fallbackUrl: String?, failureMessage: String) {
        onRestoring()
        val next = replaceView()
        stage = Stage.Loading
        if (saved != null && !saved.isEmpty && next.restoreState(saved) != null) return
        if (!fallbackUrl.isNullOrBlank()) {
            next.loadUrl(fallbackUrl)
        } else {
            stage = Stage.Blank
            onFailed(IOException(failureMessage))
        }
    }

    override fun onStart(owner: LifecycleOwner) {
        if (restorePending) restore(loadGeneration)
    }

    override fun onStop(owner: LifecycleOwner) {
        flushPendingStateSave()
    }

    private companion object {
        const val TAG = "DashboardBrowser"
        const val SHELL_SCRIPT_ASSET = "dashboard/shell_bridge.js"
        const val INTERCEPT_TIMEOUT_MS = 10_000L
        const val FONT_URL_PREFIX = "/__rosetta_fonts/"
        const val UNRESPONSIVE_TERMINATE_MS = 10_000L
        const val SAVE_STATE_DEBOUNCE_MS = 500L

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
    }
}

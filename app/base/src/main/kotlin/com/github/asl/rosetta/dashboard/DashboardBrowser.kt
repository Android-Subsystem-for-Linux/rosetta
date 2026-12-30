package com.github.asl.rosetta.dashboard

import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.MutableContextWrapper
import android.content.pm.ApplicationInfo
import android.content.res.Configuration
import android.graphics.Bitmap
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import android.view.Window
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.compose.ui.unit.IntSize
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import java.io.IOException
import kotlin.coroutines.resume
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Process-scoped WebView host: prewarms and owns the active [WebView] across shell Activity
 * lifecycles while observing [surfaceState] from [DashboardHost] as the single source of truth.
 *
 * Delegates static SPA/font interception to [DashboardAssetInterceptor] and adapts the gRPC JS
 * bridge across three WebView tiers down to stock Android 10 (API 29, Chromium 74).
 */
class DashboardBrowser(
    context: Context,
    scope: CoroutineScope,
    private val surfaceState: StateFlow<DashboardHost.BrowserSurfaceState>,
    private val containerProvider: () -> FrameLayout?,
    private val onBackStack: (canGoBack: Boolean) -> Unit,
    private val onFailed: (Exception) -> Unit,
    private val onRestoring: () -> Unit,
    private val onPainted: () -> Unit,
    private val onActivityStarted: () -> Boolean,
) : WebViewClient(),
    DefaultLifecycleObserver {
    /** Activity-bound delegates attached while the dashboard shell Activity is alive. */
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

    private val appContext = context.applicationContext
    val cookieManager: CookieManager = CookieManager.getInstance()

    private val mainHandler = Handler(Looper.getMainLooper())
    private val originBridge = DashboardOriginBridge(cookieManager)
    private val pauseApplier = PauseApplier()

    private var host: ActivityHost? = null
    private var view: WebView? = null
    private var viewContext: MutableContextWrapper? = null
    private var bridge: DashboardBridge? = null
    internal var lastUrl: String? = null
        private set
    private var stage = Stage.Blank
    private var restorePending = false
    private var loadGeneration = 0L
    private var densityProbeGeneration = 0L
    private var visualStateRequest = 0L
    private var readyVisualStateRequest = 0L
    private var lastConfig: DashboardWebViewConfigurator.ConfigFingerprint? = null

    private val stateSaver = DashboardStateSaver(
        handler = mainHandler,
        debounceMs = SAVE_STATE_DEBOUNCE_MS,
        activeView = { view },
        canSave = { stage == Stage.Showing },
    )

    private val renderProcessClient = DashboardRendererWatchdog(
        handler = mainHandler,
        terminateMs = UNRESPONSIVE_TERMINATE_MS,
        isCurrentView = { it === view },
        shouldWatch = { !surfaceState.value.paused && stage == Stage.Showing },
        describeStage = { stage.name },
    )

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

    /** Binds shell Activity context and delegates without disturbing the running [WebView]. */
    fun attachActivity(next: ActivityHost, suppressRestore: Boolean = false) {
        host?.let { detachActivity(it.activity) }
        host = next
        next.activity.lifecycle.addObserver(this)
        viewContext?.baseContext = next.activity
        val config = next.activity.resources.configuration
        view?.let { current ->
            current.webChromeClient = next.prompts
            current.setDownloadListener(next.prompts)
            applyConfiguration(current, config)
            DashboardWebViewConfigurator.applyBackgroundColor(
                current,
                host?.activity ?: appContext,
                surfaceState.value,
            )
        }
        if (!suppressRestore && restorePending &&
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
        val next = DashboardWebViewConfigurator.ConfigFingerprint.from(config)
        if (next == lastConfig) return
        val densityChanged = lastConfig != null && lastConfig?.densityDpi != next.densityDpi
        lastConfig = next
        target.dispatchConfigurationChanged(config)
        if (densityChanged && stage != Stage.Blank && next.densityDpi > 0) {
            val probeId = ++densityProbeGeneration
            val generation = loadGeneration
            DashboardWebViewConfigurator.probeDensityAfterConfigChange(
                target = target,
                densityDpi = next.densityDpi,
                isStillCurrent = {
                    probeId == densityProbeGeneration &&
                        generation == loadGeneration &&
                        target === view &&
                        stage != Stage.Blank
                },
                onMismatch = { recreateForDensityChange(target) },
            )
        }
    }

    private fun recreateForDensityChange(current: WebView) {
        stateSaver.cancel()
        val currentUrl = current.url?.takeIf { it.isNotBlank() } ?: lastUrl
        val saved = Bundle().also(current::saveState)
        stateSaver.savedState = saved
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

    /** Detaches shell Activity references and resets the wrapper context while keeping the page. */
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
     * Captures the currently attached [WebView]'s rendered surface via `PixelCopy` into an
     * `ARGB_8888` bitmap and invokes [onResult] on the main thread (or with `null` if unavailable).
     */
    fun capturePixels(window: Window, onResult: (Bitmap?) -> Unit) {
        DashboardWebViewConfigurator.capturePixels(view, window, mainHandler, onResult)
    }

    fun focusForAccessibility() {
        if (surfaceState.value.interactive) {
            view?.requestFocus()
        }
    }

    /**
     * Loads [url] belonging to [origin] with [page]. Reuses the prewarmed blank view on initial
     * startup; pass [freshSession] = true on retry to discard prior history/state.
     */
    fun load(origin: String, url: String, page: DashboardBridge, freshSession: Boolean = false) {
        loadGeneration++
        restorePending = false
        stateSaver.cancel()
        stateSaver.savedState = null
        lastUrl = url
        originBridge.setOrigin(origin)
        onBackStack(false)
        val current = if (freshSession) replaceView() else (view ?: replaceView())
        bridge = page
        originBridge.ensureForOrigin(current, origin, page.server)
        stage = Stage.Loading
        current.loadUrl(url)
    }

    fun goBack() {
        view?.goBack()
    }

    private fun replaceView(): WebView {
        discardView()
        val wrapper = MutableContextWrapper(host?.activity ?: appContext)
        lastConfig = DashboardWebViewConfigurator.ConfigFingerprint.from(
            wrapper.resources.configuration,
        )
        val next = WebView(wrapper)
        configureView(next)
        originBridge.attachIfOriginSet(next, bridge?.server)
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
        DashboardWebViewConfigurator.applyBackgroundColor(
            target,
            host?.activity ?: appContext,
            surfaceState.value,
        )
        target.settings.javaScriptEnabled = true
        target.settings.domStorageEnabled = true
        target.settings.allowFileAccess = false
        target.settings.allowContentAccess = false
        // Disable Chromium's heuristic TextAutosizer and lock internal textZoom so every rem value
        // scales proportionally and predictably via CSS --rosetta-font-scale from DashboardViewport.
        target.settings.layoutAlgorithm = WebSettings.LayoutAlgorithm.NORMAL
        target.settings.textZoom = 100
        target.isVerticalScrollBarEnabled = false
        target.isHorizontalScrollBarEnabled = false
        DashboardWebViewConfigurator.disableAutoDarkening(target.settings)
        target.webViewClient = this
        target.setWebViewRenderProcessClient(renderProcessClient)
        host?.prompts?.let { prompts ->
            target.webChromeClient = prompts
            target.setDownloadListener(prompts)
        }
    }

    private fun discardView() {
        densityProbeGeneration++
        stateSaver.cancel()
        originBridge.close()
        val old = view ?: return
        view = null
        viewContext?.baseContext = appContext
        viewContext = null
        pauseApplier.clear(old)
        detachAndDestroy(old)
    }

    private fun detachAndDestroy(target: WebView) {
        renderProcessClient.cancel()
        target.removeOnLayoutChangeListener(layoutListener)
        target.setWebViewRenderProcessClient(null)
        target.webChromeClient = null
        target.setDownloadListener(null)
        (target.parent as? ViewGroup)?.removeView(target)
        target.destroy()
    }

    private fun applySurfaceState(target: WebView, state: DashboardHost.BrowserSurfaceState) {
        DashboardWebViewConfigurator.applyBackgroundColor(
            target,
            host?.activity ?: appContext,
            state,
        )
        DashboardWebViewConfigurator.applyInteractive(target, state.interactive)
        if (state.paused) {
            renderProcessClient.cancel()
            stateSaver.flush()
        }
        pauseApplier.apply(state.paused, target)
    }

    override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
        originBridge.onPageStarted(view)
    }

    override fun shouldInterceptRequest(
        view: WebView,
        request: WebResourceRequest,
    ): WebResourceResponse? = originBridge.intercept(request)

    /**
     * A dead WebView cannot be asked for its history; invalidate any stale bundle immediately so
     * [lastUrl] stays authoritative, and debounce [WebView.saveState] until navigation settles
     * (or flush immediately on [onStop] / pause) to keep SPA transitions off the main-thread path.
     */
    override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) {
        if (view !== this.view || stage == Stage.Blank) return
        if (!url.isNullOrBlank()) lastUrl = url
        onBackStack(view.canGoBack())
        stateSaver.markDirty()
    }

    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
        val uri = request.url
        if (originBridge.matchesOrigin(uri)) return false
        if (uri.scheme != "http" && uri.scheme != "https") return true
        try {
            host?.activity?.startActivity(Intent(Intent.ACTION_VIEW, uri))
        } catch (error: ActivityNotFoundException) {
            android.util.Log.w(TAG, "No application can open $uri", error)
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
                    stateSaver.schedule()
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
        val saved = stateSaver.savedState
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
        if (onActivityStarted()) return
        if (restorePending) restore(loadGeneration)
    }

    override fun onStop(owner: LifecycleOwner) {
        stateSaver.flush()
    }

    private companion object {
        const val TAG = "DashboardBrowser"
        const val UNRESPONSIVE_TERMINATE_MS = 10_000L
        const val SAVE_STATE_DEBOUNCE_MS = 500L
    }
}

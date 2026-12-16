package com.github.rosetta.app.dashboard

import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.os.Handler
import android.util.Log
import android.view.Window
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.Lifecycle
import com.github.rosetta.app.arcane.ArcaneBootstrap
import com.github.rosetta.app.di.ProcessScope
import com.github.rosetta.startup.StartupEngine
import java.util.Locale
import javax.inject.Inject
import javax.inject.Singleton
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject

/**
 * Process-scoped UI coordinator bridging `MainActivity` and the [StartupEngine]-orchestrated
 * dashboard runtime (`DashboardBrowser`, `DashboardBridge`, `ArcaneBootstrap`).
 */
@Singleton
class DashboardHost @Inject constructor(
    private val startupEngine: StartupEngine,
    @ProcessScope private val processScope: CoroutineScope,
) {
    /** Activity-scoped UI callbacks attached while `MainActivity` is alive. */
    class UiHost(
        val activity: ComponentActivity,
        val prompts: DashboardPrompts,
        val onPageFailed: (Exception) -> Unit,
        val onRestoring: () -> Unit,
        val onPainted: () -> Unit,
        val onOpenDisplay: (
            containerId: String,
            containerName: String,
            dark: Boolean,
            oled: Boolean,
        ) -> Unit,
    )

    private val mainScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var ui: UiHost? = null
    private var pendingContainer: FrameLayout? = null
    private var pendingInteractive = false
    private var pendingPaused = false
    private var browser: DashboardBrowser? = null
    private var activeSession: ArcaneBootstrap.Session? = null
    private var bridge: DashboardBridge? = null
    private var freshSessionPending = false
    private var pendingPageFailure: Exception? = null
    private var insetCss: Map<String, String> = emptyMap()
    private var hingeCss: Map<String, String> = emptyMap()
    private var posture = "flat"
    private var systemDark = false
    private var fontScale = DEFAULT_FONT_SCALE

    var page: DashboardBridge.Frame? = null
        private set

    var pageDark by mutableStateOf(false)
        private set

    var pageOled by mutableStateOf(false)
        private set

    private var handedOver = false

    val isReady: Boolean
        get() {
            val activeBrowser = browser ?: return false
            return handedOver && page != null &&
                (activeBrowser.isShowing || activeBrowser.hasRestorePending) &&
                activeSession?.isAlive() == true
        }

    var canGoBack by mutableStateOf(false)
        private set

    var hasOverlay by mutableStateOf(false)
        private set

    /** Called on the main thread by [DashboardStartupTasks.warmDashboardBrowser]. */
    internal fun createBrowser(context: Context): DashboardBrowser {
        browser?.let { return it }
        val activeContext = ui?.activity ?: context
        systemDark = isNightMode(activeContext)
        fontScale = clampFontScale(activeContext.resources.configuration.fontScale)
        val created = DashboardBrowser(
            context = context,
            onBackStack = { canGoBack = it },
            onFailed = ::onBrowserFailure,
            onRestoring = ::onRestoring,
            onPainted = ::onPainted,
        )
        browser = created
        created.setInteractive(pendingInteractive)
        created.setPaused(pendingPaused)
        ui?.let { active ->
            created.attachActivity(
                DashboardBrowser.ActivityHost(
                    activity = active.activity,
                    prompts = active.prompts,
                ),
            )
        }
        pendingContainer?.let(created::attachContainer)
        return created
    }

    /** Called on the main thread by [DashboardStartupTasks.loadDashboard]. */
    internal fun loadDashboard(
        session: ArcaneBootstrap.Session,
        browser: DashboardBrowser,
    ): DashboardBridge {
        activeSession = session
        hasOverlay = false
        val nextBridge = DashboardBridge(
            scope = mainScope,
            session = session,
            viewportSize = browser::viewportSize,
            viewport = ::viewportMessage,
            onScheme = ::onPageScheme,
            onOverlay = { hasOverlay = it },
            onDownload = ::onDownload,
            onOpenDisplay = ::onOpenDisplay,
        )
        bridge = nextBridge
        val fresh = freshSessionPending
        freshSessionPending = false
        browser.load(session.landingUrl, nextBridge, freshSession = fresh)
        return nextBridge
    }

    fun attachUi(next: UiHost) {
        ui = next
        browser?.attachActivity(
            DashboardBrowser.ActivityHost(
                activity = next.activity,
                prompts = next.prompts,
            ),
        )
        pendingPageFailure?.let { error ->
            pendingPageFailure = null
            next.onPageFailed(error)
        }
    }

    fun detachUi(activity: ComponentActivity) {
        val current = ui ?: return
        if (current.activity !== activity) return
        browser?.detachActivity(activity)
        ui = null
    }

    fun attachContainer(container: FrameLayout) {
        pendingContainer = container
        browser?.attachContainer(container)
    }

    fun detachContainer(container: FrameLayout) {
        if (pendingContainer === container) pendingContainer = null
        browser?.detachContainer(container)
    }

    fun setInteractive(value: Boolean) {
        pendingInteractive = value
        browser?.setInteractive(value)
    }

    fun setPaused(value: Boolean) {
        pendingPaused = value
        browser?.setPaused(value)
    }

    fun capturePixels(window: Window, handler: Handler, onResult: (Bitmap?) -> Unit) {
        val activeBrowser = browser ?: return onResult(null)
        activeBrowser.capturePixels(window, handler, onResult)
    }

    suspend fun awaitVisualStateReady(timeoutMs: Long) {
        browser?.awaitVisualStateReady(timeoutMs)
    }

    fun focusForAccessibility() {
        pendingInteractive = true
        browser?.focusForAccessibility()
    }

    fun focusTitle() {
        bridge?.focusTitle()
    }

    fun onConfigurationChanged(config: Configuration) {
        browser?.onConfigurationChanged(config)
        val clamped = clampFontScale(config.fontScale)
        if (clamped != fontScale) {
            fontScale = clamped
            bridge?.post(viewportMessage())
        }
    }

    fun handleBack() {
        if (hasOverlay) {
            bridge?.dismissOverlay()
        } else {
            browser?.goBack()
        }
    }

    fun goBack() {
        browser?.goBack()
    }

    fun updateViewport(
        insets: Map<String, String>,
        hinge: Map<String, String>,
        posture: String,
        dark: Boolean,
        fontScale: Float,
    ) {
        systemDark = dark
        insetCss = insets
        hingeCss = hinge
        this.posture = posture
        this.fontScale = clampFontScale(fontScale)
        bridge?.post(viewportMessage())
    }

    fun markHandedOver(frame: DashboardBridge.Frame) {
        page = frame
        pageDark = frame.dark
        pageOled = frame.oled
        browser?.setPageScheme(frame.dark, frame.oled)
        handedOver = true
    }

    /**
     * Joins any in-flight startup DAG (including one launched from [RosettaApplication.onCreate])
     * and waits for the first measured frame on [lifecycle].
     */
    suspend fun awaitFirstFrame(lifecycle: Lifecycle): DashboardBridge.Frame {
        withContext(Dispatchers.Main.immediate) {
            if (activeSession?.isAlive() == false) {
                resetBackend(forceRebindEngine = true)
            }
        }
        processScope.launch {
            runCatching {
                startupEngine.awaitTask<Unit>(DashboardStartupTasks.TASK_LOOPBACK_DEFAULT_IP)
            }.onFailure { error -> Log.w(TAG, "Unable to set default daemon ip", error) }
        }
        val activeBridge = startupEngine.awaitTask<DashboardBridge>(
            DashboardStartupTasks.TASK_DASHBOARD_LOAD,
        )
        return activeBridge.firstFrame(lifecycle)
    }

    /** Invalidates only the affected startup subgraph and requests a fresh WebView on reload. */
    fun retry() {
        freshSessionPending = true
        pendingPageFailure = null
        handedOver = false
        hasOverlay = false
        bridge = null
        resetBackend(forceRebindEngine = false)
    }

    private fun resetBackend(forceRebindEngine: Boolean) {
        val engineConn = startupEngine.getCompletedOrNull<ArcaneBootstrap.EngineConnection>(
            DashboardStartupTasks.TASK_SUPERVISOR_ENGINE,
        )
        if (!forceRebindEngine && engineConn != null && engineConn.isAlive()) {
            startupEngine.invalidate(DashboardStartupTasks.TASK_ARCANE_CONTAINER)
        } else {
            runCatching { engineConn?.close() }.onFailure {}
            activeSession = null
            startupEngine.invalidate(DashboardStartupTasks.TASK_SUPERVISOR_ENGINE)
        }
    }

    private fun onBrowserFailure(error: Exception) {
        Log.e(TAG, "Dashboard page failed", error)
        if (bridge?.fail(error) == true) return
        handedOver = false
        val active = ui
        if (active != null) {
            active.onPageFailed(error)
        } else {
            pendingPageFailure = error
        }
    }

    private fun onRestoring() {
        ui?.onRestoring?.invoke()
    }

    private fun onPainted() {
        ui?.onPainted?.invoke()
    }

    private fun onPageScheme(dark: Boolean, oled: Boolean) {
        pageDark = dark
        pageOled = oled
        browser?.setPageScheme(dark, oled)
    }

    private fun onDownload(name: String, data: ByteArray) {
        ui?.prompts?.save(name, data)
    }

    private fun onOpenDisplay(
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        ui?.onOpenDisplay?.invoke(containerId, containerName, dark, oled)
    }

    /** Safe-area, hinge, and typography scale CSS variables sent to the dashboard document. */
    private fun viewportMessage(): JsonObject = buildJsonObject {
        put("type", "viewport")
        putJsonObject("properties") {
            for ((key, value) in insetCss + hingeCss) put(key, value)
            put("--rosetta-font-scale", String.format(Locale.US, "%.3f", fontScale))
        }
        put("posture", posture)
        put("systemDark", systemDark)
    }

    private fun clampFontScale(scale: Float): Float = scale.coerceIn(MIN_FONT_SCALE, MAX_FONT_SCALE)

    private fun isNightMode(context: Context): Boolean =
        (context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES

    private companion object {
        const val TAG = "DashboardHost"
        const val DEFAULT_FONT_SCALE = 1.0f
        const val MIN_FONT_SCALE = 0.85f
        const val MAX_FONT_SCALE = 1.30f
    }
}

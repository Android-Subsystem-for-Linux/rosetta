package com.github.asl.rosetta.dashboard

import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.util.Log
import android.view.Window
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.Lifecycle
import com.github.asl.rosetta.arcane.ArcaneBootstrap
import com.github.asl.rosetta.di.ProcessScope
import com.github.asl.startup.StartupEngine
import dagger.hilt.android.qualifiers.ApplicationContext
import java.util.Locale
import javax.inject.Inject
import javax.inject.Singleton
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.getAndUpdate
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import okhttp3.OkHttpClient

/**
 * Process-scoped UI coordinator bridging `MainActivity` and the [StartupEngine]-orchestrated
 * dashboard runtime (`DashboardBrowser`, `DashboardBridge`, `ArcaneBootstrap`).
 */
@Singleton
class DashboardHost @Inject constructor(
    @ApplicationContext private val applicationContext: Context,
    private val startupEngine: StartupEngine,
    private val arcaneBootstrap: ArcaneBootstrap,
    @ProcessScope private val processScope: CoroutineScope,
    private val httpClient: OkHttpClient,
) {
    /** Activity-scoped UI callbacks attached while `MainActivity` is alive. */
    class UiHost(
        val activity: ComponentActivity,
        val prompts: DashboardPrompts,
        val onRestoring: () -> Unit,
        val onPainted: () -> Unit,
        val onOpenDisplay: (
            containerId: String,
            containerName: String,
            dark: Boolean,
            oled: Boolean,
        ) -> Unit,
        val onOpenPermissions: () -> Unit,
    )

    /** Single source of truth for WebView interactivity, pause state, and page theme. */
    data class BrowserSurfaceState(
        val interactive: Boolean = false,
        val paused: Boolean = false,
        val dark: Boolean = false,
        val oled: Boolean = false,
        val schemeKnown: Boolean = false,
    )

    /** Safe-area, hinge, posture, and typography scale CSS state sent to the dashboard document. */
    data class ViewportState(
        val insets: Map<String, String> = emptyMap(),
        val hinge: Map<String, String> = emptyMap(),
        val posture: String = "flat",
        val systemDark: Boolean = false,
        val fontScale: Float = DEFAULT_FONT_SCALE,
    ) {
        fun toMessage(): JsonObject = buildJsonObject {
            put("type", "viewport")
            putJsonObject("properties") {
                for ((key, value) in insets + hinge) put(key, value)
                put("--rosetta-font-scale", String.format(Locale.US, "%.3f", fontScale))
            }
            put("posture", posture)
            put("systemDark", systemDark)
        }
    }

    private val mainScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val _surfaceState = MutableStateFlow(BrowserSurfaceState())
    private val _viewportState = MutableStateFlow(ViewportState())
    private val _pageFailure = MutableStateFlow<Exception?>(null)

    private var ui: UiHost? = null
    private var container: FrameLayout? = null
    private var browser: DashboardBrowser? = null
    private var activeSession: ArcaneBootstrap.Session? = null
    private var bridge: DashboardBridge? = null
    private var freshSessionPending = false
    private var handedOver = false

    val surfaceState: StateFlow<BrowserSurfaceState> = _surfaceState.asStateFlow()
    val viewportState: StateFlow<ViewportState> = _viewportState.asStateFlow()
    val pageFailure: StateFlow<Exception?> = _pageFailure.asStateFlow()

    var page: DashboardBridge.Frame? = null
        private set

    val pageDark: Boolean get() = _surfaceState.value.dark

    val pageOled: Boolean get() = _surfaceState.value.oled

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

    init {
        mainScope.launch {
            _viewportState.drop(1).collect { viewport ->
                bridge?.post(viewport.toMessage())
            }
        }
    }

    /** Called on the main thread by [DashboardStartupTasks.warmDashboardBrowser]. */
    internal fun createBrowser(context: Context): DashboardBrowser {
        browser?.let { return it }
        val activeContext = ui?.activity ?: context
        _viewportState.update {
            it.copy(
                systemDark = isNightMode(activeContext),
                fontScale = clampFontScale(activeContext.resources.configuration.fontScale),
            )
        }
        val created = DashboardBrowser(
            context = context,
            scope = mainScope,
            httpClient = httpClient,
            surfaceState = surfaceState,
            containerProvider = { container },
            onBackStack = { canGoBack = it },
            onFailed = ::onBrowserFailure,
            onRestoring = ::onRestoring,
            onPainted = ::onPainted,
        )
        browser = created
        ui?.let { active ->
            created.attachActivity(
                DashboardBrowser.ActivityHost(
                    activity = active.activity,
                    prompts = active.prompts,
                ),
            )
        }
        return created
    }

    /** Called on the main thread by [DashboardStartupTasks.loadDashboard]. */
    internal fun loadDashboard(
        session: ArcaneBootstrap.Session,
        browser: DashboardBrowser,
    ): DashboardBridge {
        activeSession = session
        hasOverlay = false
        bridge?.close()
        val nextBridge = DashboardBridge(
            applicationContext = applicationContext,
            parentScope = mainScope,
            session = session,
            viewportSize = browser::viewportSize,
            viewport = { _viewportState.value.toMessage() },
            onScheme = ::onPageScheme,
            onOverlay = { hasOverlay = it },
            onDownload = ::onDownload,
            onOpenDisplay = ::onOpenDisplay,
            onOpenPermissions = ::onOpenPermissions,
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
    }

    fun detachUi(activity: ComponentActivity) {
        val current = ui ?: return
        if (current.activity !== activity) return
        browser?.detachActivity(activity)
        ui = null
    }

    fun attachContainer(next: FrameLayout) {
        if (container === next) return
        container?.let { browser?.unmountFrom(it) }
        container = next
        browser?.mountInto(next)
    }

    fun detachContainer(target: FrameLayout) {
        if (container !== target) return
        container = null
        browser?.unmountFrom(target)
    }

    fun setInteractive(value: Boolean) {
        _surfaceState.update { it.copy(interactive = value) }
    }

    fun setPaused(value: Boolean) {
        _surfaceState.update { it.copy(paused = value) }
    }

    fun consumePageFailure(): Exception? = _pageFailure.getAndUpdate { null }

    fun capturePixels(window: Window, onResult: (Bitmap?) -> Unit) {
        val activeBrowser = browser ?: return onResult(null)
        activeBrowser.capturePixels(window, onResult)
    }

    suspend fun awaitVisualStateReady(timeoutMs: Long) {
        browser?.awaitVisualStateReady(timeoutMs)
    }

    fun focusForAccessibility() {
        browser?.focusForAccessibility()
    }

    fun focusTitle() {
        bridge?.focusTitle()
    }

    fun onConfigurationChanged(config: Configuration) {
        browser?.onConfigurationChanged(config)
        val clamped = clampFontScale(config.fontScale)
        _viewportState.update { it.copy(fontScale = clamped) }
    }

    fun handleBack() {
        if (hasOverlay) {
            bridge?.dismissOverlay()
        } else {
            browser?.goBack()
        }
    }

    fun updateViewport(
        insets: Map<String, String>,
        hinge: Map<String, String>,
        posture: String,
        dark: Boolean,
        fontScale: Float,
    ) {
        _viewportState.value = ViewportState(
            insets = insets,
            hinge = hinge,
            posture = posture,
            systemDark = dark,
            fontScale = clampFontScale(fontScale),
        )
    }

    fun markHandedOver(frame: DashboardBridge.Frame) {
        page = frame
        _surfaceState.update {
            it.copy(dark = frame.dark, oled = frame.oled, schemeKnown = true)
        }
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
            try {
                startupEngine.awaitTask<Unit>(DashboardStartupTasks.TASK_LOOPBACK_DEFAULT_IP)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                Log.w(TAG, "Unable to set default daemon ip", error)
            }
        }
        val activeBridge = startupEngine.awaitTask<DashboardBridge>(
            DashboardStartupTasks.TASK_DASHBOARD_LOAD,
        )
        return activeBridge.firstFrame(lifecycle)
    }

    /** Invalidates only the affected startup subgraph and requests a fresh WebView on reload. */
    fun retry() {
        freshSessionPending = true
        _pageFailure.value = null
        handedOver = false
        hasOverlay = false
        bridge?.close()
        bridge = null
        resetBackend(forceRebindEngine = false)
    }

    private fun resetBackend(forceRebindEngine: Boolean) {
        val engineConn = startupEngine.getCompletedOrNull<ArcaneBootstrap.EngineConnection>(
            DashboardStartupTasks.TASK_BOSS_ENGINE,
        )
        if (!forceRebindEngine && engineConn != null && engineConn.isAlive()) {
            startupEngine.invalidate(DashboardStartupTasks.TASK_ARCANE_CONTAINER)
        } else {
            arcaneBootstrap.releaseConnection()
            runCatching { engineConn?.close() }.onFailure {}
            activeSession = null
            startupEngine.invalidate(DashboardStartupTasks.TASK_BOSS_ENGINE)
        }
    }

    private fun onBrowserFailure(error: Exception) {
        Log.e(TAG, "Dashboard page failed", error)
        if (bridge?.fail(error) == true) return
        handedOver = false
        _pageFailure.value = error
    }

    private fun onRestoring() {
        ui?.onRestoring?.invoke()
    }

    private fun onPainted() {
        ui?.onPainted?.invoke()
    }

    private fun onPageScheme(dark: Boolean, oled: Boolean) {
        _surfaceState.update { it.copy(dark = dark, oled = oled, schemeKnown = true) }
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

    private fun onOpenPermissions() {
        ui?.onOpenPermissions?.invoke()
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

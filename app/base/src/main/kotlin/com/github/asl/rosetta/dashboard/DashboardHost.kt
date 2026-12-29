package com.github.asl.rosetta.dashboard

import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.net.Uri
import android.util.Log
import android.view.Window
import android.webkit.CookieManager
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.Lifecycle
import com.github.asl.binder.BinderRpc
import com.github.asl.dashboard.proto.ViewportUpdate
import com.github.asl.grpcjsb.webview.WebViewOriginPolicy
import com.github.asl.process.Supervisor
import com.github.asl.process.SupervisorClient
import com.github.asl.rosetta.di.ProcessScope
import com.github.asl.rosetta.webui.WebUiClient
import com.github.asl.rosetta.webui.WebUiControl
import com.github.asl.startup.StartupEngine
import com.github.asl.sys.engine.EngineControl
import com.github.asl.sys.engine.EngineControlBinder
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
import javax.inject.Inject
import javax.inject.Singleton
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.getAndUpdate
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject

/**
 * Process-scoped UI coordinator bridging [com.github.asl.rosetta.MainFragment] and the
 * [StartupEngine]-orchestrated dashboard runtime (`DashboardBrowser`, `DashboardBridge`,
 * `WebUiClient`, `SupervisorClient`).
 */
@Singleton
class DashboardHost @Inject constructor(
    private val startupEngine: StartupEngine,
    @ProcessScope private val processScope: CoroutineScope,
) {
    /** Live Binder connection to `:supervisor` and the persistent Docker engine employee. */
    class EngineConnection(
        val supervisor: Supervisor,
        val engine: EngineControl,
        val socketPath: String,
        private val supervisorLease: AutoCloseable,
    ) : AutoCloseable {
        private val closed = AtomicBoolean(false)

        fun isAlive(): Boolean = !closed.get() &&
            BinderRpc.binderOf(supervisor).isBinderAlive &&
            BinderRpc.binderOf(engine).isBinderAlive

        override fun close() {
            if (!closed.compareAndSet(false, true)) return
            supervisorLease.close()
        }
    }

    /** Ready `:webui` backend session paired with its backing [EngineConnection]. */
    class Session(
        val connection: EngineConnection,
        val webUi: WebUiControl,
        val port: Int,
        val origin: String,
        val cookies: List<String>,
    ) {
        val supervisor: Supervisor get() = connection.supervisor
        val engine: EngineControl get() = connection.engine
        val landingUrl: String = "$origin/containers"

        fun isAlive(): Boolean = connection.isAlive() &&
            BinderRpc.binderOf(webUi).isBinderAlive
    }

    /** UI callbacks attached while [com.github.asl.rosetta.MainFragment] view is alive. */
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
        fun toProto(): ViewportUpdate = ViewportUpdate.newBuilder()
            .putAllCssProperties(insets + hinge)
            .putCssProperties("--rosetta-font-scale", String.format(Locale.US, "%.3f", fontScale))
            .setPosture(posture)
            .setSystemDark(systemDark)
            .build()
    }

    private val mainScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val _surfaceState = MutableStateFlow(BrowserSurfaceState())
    private val viewportState = MutableStateFlow(ViewportState())
    private val _pageFailure = MutableStateFlow<Exception?>(null)
    private val connectionLock = Any()
    private var connectionGeneration = 0L
    private var activeConnection: EngineConnection? = null

    private var ui: UiHost? = null
    private var container: FrameLayout? = null
    private var browser: DashboardBrowser? = null
    private var activeSession: Session? = null
    private var activeOriginPolicy: WebViewOriginPolicy? = null
    private var bridge: DashboardBridge? = null
    private var freshSessionPending = false
    private var handedOver = false

    val surfaceState: StateFlow<BrowserSurfaceState> = _surfaceState.asStateFlow()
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
            viewportState.drop(1).collect { viewport ->
                bridge?.sendViewport(viewport.toProto())
            }
        }
    }

    fun isSameOrigin(uri: Uri): Boolean = activeOriginPolicy?.matches(uri) == true

    internal suspend fun connectEngine(): EngineConnection {
        val generation = synchronized(connectionLock) { connectionGeneration }
        val lease = SupervisorClient.acquire(startForeground = true)
        val connection = try {
            val supervisor = withTimeout(ENGINE_TIMEOUT) { lease.awaitSupervisor() }
            val engine = awaitEngine(supervisor)
            EngineConnection(
                supervisor = supervisor,
                engine = engine,
                socketPath = engine.socketPath(),
                supervisorLease = lease,
            )
        } catch (error: Throwable) {
            lease.close()
            throw error
        }
        val stale: EngineConnection?
        val superseded: Boolean
        synchronized(connectionLock) {
            if (connectionGeneration != generation) {
                superseded = true
                stale = connection
            } else {
                superseded = false
                stale = activeConnection
                activeConnection = connection
            }
        }
        runCatching { stale?.close() }.onFailure {}
        if (superseded) {
            throw CancellationException("Engine connection invalidated during retry")
        }
        return connection
    }

    internal suspend fun ensureLoopbackDefaultIp(engine: EngineControl) {
        val raw = engine.readConfig().trim()
        val parsed = JSON.parseToJsonElement(raw.ifEmpty { "{}" }).jsonObject
        if (parsed.containsKey("ip")) return
        val updated = buildJsonObject {
            for ((k, v) in parsed) put(k, v)
            put("ip", JsonPrimitive("127.0.0.1"))
        }
        engine.updateConfig(updated.toString())
    }

    internal suspend fun startWebUi(webUi: WebUiControl, connection: EngineConnection): Session {
        val port = webUi.ensureStarted(connection.socketPath)
        val origin = "$LOOPBACK_SCHEME://$LOOPBACK_HOST:$port"
        val cookies = webUi.mintLocalSession()
        return Session(
            connection = connection,
            webUi = webUi,
            port = port,
            origin = origin,
            cookies = cookies,
        )
    }

    /** Called on the main thread by [DashboardStartupTasks.warmDashboardBrowser]. */
    internal fun createBrowser(context: Context): DashboardBrowser {
        browser?.let { return it }
        val activeContext = ui?.activity ?: context
        viewportState.update {
            it.copy(
                systemDark = isNightMode(activeContext),
                fontScale = clampFontScale(activeContext.resources.configuration.fontScale),
            )
        }
        val created = DashboardBrowser(
            context = context,
            scope = mainScope,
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
    internal fun loadDashboard(session: Session, browser: DashboardBrowser): DashboardBridge {
        activeSession = session
        activeOriginPolicy = WebViewOriginPolicy.of(session.origin)
        syncResponseCookies(browser.cookieManager, session.origin, session.cookies)
        hasOverlay = false
        bridge?.close()
        val nextBridge = DashboardBridge(
            session = session,
            viewportSize = browser::viewportSize,
            postVisualState = browser::postVisualStateCallback,
            viewport = { viewportState.value.toProto() },
            onScheme = ::onPageScheme,
            onOverlay = { hasOverlay = it },
            onDownload = ::onDownload,
            onPickDocument = ::pickDocument,
            onOpenDisplay = ::onOpenDisplay,
            onOpenPermissions = ::onOpenPermissions,
        )
        bridge = nextBridge
        val fresh = freshSessionPending
        freshSessionPending = false
        browser.load(
            origin = session.origin,
            url = session.landingUrl,
            page = nextBridge,
            freshSession = fresh,
        )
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
        viewportState.update { it.copy(fontScale = clamped) }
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
        viewportState.value = ViewportState(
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
     * Joins any in-flight startup DAG (including one launched from
     * [com.github.asl.rosetta.RosettaApplication.onCreate]) and waits for the first measured frame
     * on [lifecycle].
     */
    suspend fun awaitFirstFrame(lifecycle: Lifecycle): DashboardBridge.Frame {
        withContext(Dispatchers.Main.immediate) {
            if (activeSession?.isAlive() == false) {
                resetBackend()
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
        resetBackend()
    }

    private fun releaseConnection() {
        val previous = synchronized(connectionLock) {
            connectionGeneration++
            activeConnection.also { activeConnection = null }
        }
        runCatching { previous?.close() }.onFailure {}
    }

    private fun resetBackend() {
        val engineConn = startupEngine.getCompletedOrNull<EngineConnection>(
            DashboardStartupTasks.TASK_SUPERVISOR_ENGINE,
        )
        val engineAlive = engineConn != null && engineConn.isAlive()
        val webUiAlive = WebUiClient.isAlive()
        activeSession = null
        activeOriginPolicy = null
        if (!engineAlive) {
            releaseConnection()
            runCatching { engineConn?.close() }.onFailure {}
            startupEngine.invalidate(DashboardStartupTasks.TASK_SUPERVISOR_ENGINE)
        }
        if (!webUiAlive) {
            WebUiClient.reconnect()
            startupEngine.invalidate(DashboardStartupTasks.TASK_WEBUI_CONNECT)
        }
        if (engineAlive && webUiAlive) {
            startupEngine.invalidate(DashboardStartupTasks.TASK_WEBUI_READY)
        }
    }

    private suspend fun awaitEngine(supervisor: Supervisor): EngineControl =
        withTimeout(ENGINE_TIMEOUT) {
            var interval = POLL_INITIAL_INTERVAL
            var endpoint = supervisor.find(ENGINE_ROLE_NAME)?.endpoint
            while (endpoint == null) {
                delay(interval)
                interval = nextPollInterval(interval)
                endpoint = supervisor.find(ENGINE_ROLE_NAME)?.endpoint
            }
            EngineControlBinder.asClient(endpoint)
        }

    private fun syncResponseCookies(
        cookieManager: CookieManager,
        url: String,
        cookies: List<String>,
    ) {
        if (cookies.isEmpty()) return
        for (cookie in cookies) cookieManager.setCookie(url, cookie)
        cookieManager.flush()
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

    private suspend fun pickDocument(mimeTypes: Array<String>): Uri? =
        withContext(Dispatchers.Main) {
            ui?.prompts?.pickDocument(mimeTypes)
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

    private fun nextPollInterval(current: Duration): Duration =
        (current * 2).coerceAtMost(POLL_MAX_INTERVAL)

    private companion object {
        const val TAG = "DashboardHost"
        const val LOOPBACK_SCHEME = "http"
        const val LOOPBACK_HOST = "127.0.0.1"
        const val ENGINE_ROLE_NAME = "engine"
        const val DEFAULT_FONT_SCALE = 1.0f
        const val MIN_FONT_SCALE = 0.85f
        const val MAX_FONT_SCALE = 1.30f
        val JSON = Json { ignoreUnknownKeys = true }
        val POLL_INITIAL_INTERVAL = 25.milliseconds
        val POLL_MAX_INTERVAL = 250.milliseconds
        val ENGINE_TIMEOUT = 45.seconds
    }
}

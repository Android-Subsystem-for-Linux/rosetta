package com.github.asl.rosetta.dashboard

import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.net.Uri
import android.util.Log
import android.view.Window
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.Lifecycle
import com.github.asl.binder.BinderRpc
import com.github.asl.dashboard.proto.ViewportUpdate
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.grpcjsb.webview.WebViewOriginPolicy
import com.github.asl.process.Supervisor
import com.github.asl.rosetta.di.ProcessScope
import com.github.asl.rosetta.webui.WebUiClient
import com.github.asl.rosetta.webui.WebUiControl
import com.github.asl.startup.StartupEngine
import com.github.asl.sys.engine.EngineControl
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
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

    /** Safe-area, hinge, posture, IME, and typography scale CSS state sent to the dashboard. */
    data class ViewportState(
        val insets: Map<String, String> = emptyMap(),
        val hinge: Map<String, String> = emptyMap(),
        val posture: String = "flat",
        val systemDark: Boolean = false,
        val fontScale: Float = DashboardShellActions.DEFAULT_FONT_SCALE,
        val imeOpen: Boolean = false,
    ) {
        fun toProto(): ViewportUpdate = ViewportUpdate.newBuilder()
            .putAllCssProperties(insets + hinge)
            .putCssProperties("--rosetta-font-scale", String.format(Locale.US, "%.3f", fontScale))
            .setPosture(posture)
            .setSystemDark(systemDark)
            .setImeOpen(imeOpen)
            .build()
    }

    private val mainScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val _surfaceState = MutableStateFlow(BrowserSurfaceState())
    private val viewportState = MutableStateFlow(ViewportState())
    private val _pageFailure = MutableStateFlow<Exception?>(null)
    private val engineConnector = DashboardEngineConnector()

    private var ui: UiHost? = null
    private var container: FrameLayout? = null
    private var browser: DashboardBrowser? = null
    private var activeSession: Session? = null
    private var activeOriginPolicy: WebViewOriginPolicy? = null
    private var bridge: DashboardBridge? = null
    private var freshSessionPending = false
    private var handedOver = false

    private val backendRecovery = DashboardBackendRecovery(
        mainScope = mainScope,
        isHandedOver = { handedOver },
        isUiStarted = ::isUiStarted,
        activeSession = { activeSession },
        currentLastUrl = { browser?.lastUrl },
        onPrepareRecovery = ::prepareBackendRecovery,
        reloadDashboard = {
            startupEngine.awaitTask<DashboardBridge>(DashboardStartupTasks.TASK_DASHBOARD_LOAD)
        },
        onRecoveryFailed = ::onBackendRecoveryFailed,
        syncCookies = { origin, cookies ->
            val activeBrowser = browser ?: return@DashboardBackendRecovery false
            DashboardShellActions.syncResponseCookies(activeBrowser.cookieManager, origin, cookies)
            true
        },
    )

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
                !backendRecovery.hasPendingOrActiveRecovery &&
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
        mainScope.launch {
            WebUiClient.state.collect(backendRecovery::onWebUiStateChanged)
        }
    }

    fun isSameOrigin(uri: Uri): Boolean = activeOriginPolicy?.matches(uri) == true

    internal suspend fun connectEngine(): EngineConnection = engineConnector.connect()

    internal suspend fun ensureLoopbackDefaultIp(engine: EngineControl) =
        engineConnector.ensureLoopbackDefaultIp(engine)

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
                systemDark = DashboardShellActions.isNightMode(activeContext),
                fontScale = DashboardShellActions.clampFontScale(
                    activeContext.resources.configuration.fontScale,
                ),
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
            onActivityStarted = backendRecovery::maybeRecoverOnForeground,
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
        DashboardShellActions.syncResponseCookies(
            browser.cookieManager,
            session.origin,
            session.cookies,
        )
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
            onRefreshLocalSession = backendRecovery::refreshLocalSession,
            onReadClipboard = ::onReadClipboard,
            onWriteClipboard = ::onWriteClipboard,
            onOpenExternalUrl = ::onOpenExternalUrl,
            onOpenDisplay = ::onOpenDisplay,
            onOpenPermissions = ::onOpenPermissions,
        )
        bridge = nextBridge
        val fresh = freshSessionPending
        freshSessionPending = false
        val recoveryPath = backendRecovery.consumeRecoveryPath()
        val targetUrl = if (recoveryPath != null) {
            "${session.origin}$recoveryPath"
        } else {
            session.landingUrl
        }
        browser.load(
            origin = session.origin,
            url = targetUrl,
            page = nextBridge,
            freshSession = fresh,
        )
        return nextBridge
    }

    fun attachUi(next: UiHost) {
        ui = next
        val recovering = backendRecovery.maybeRecoverOnForeground()
        browser?.attachActivity(
            DashboardBrowser.ActivityHost(
                activity = next.activity,
                prompts = next.prompts,
            ),
            suppressRestore = recovering,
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
        val clamped = DashboardShellActions.clampFontScale(config.fontScale)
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
        imeOpen: Boolean,
    ) {
        viewportState.value = ViewportState(
            insets = insets,
            hinge = hinge,
            posture = posture,
            systemDark = dark,
            fontScale = DashboardShellActions.clampFontScale(fontScale),
            imeOpen = imeOpen,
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
            val wasRecovering = backendRecovery.hasPendingOrActiveRecovery
            backendRecovery.cancel()
            handedOver = false
            if (wasRecovering || activeSession?.isAlive() == false) {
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
        backendRecovery.cancel()
        freshSessionPending = true
        _pageFailure.value = null
        handedOver = false
        hasOverlay = false
        bridge?.close()
        bridge = null
        resetBackend()
    }

    private fun resetBackend() {
        val engineConn = startupEngine.getCompletedOrNull<EngineConnection>(
            DashboardStartupTasks.TASK_SUPERVISOR_ENGINE,
        )
        val engineAlive = engineConn != null && engineConn.isAlive()
        val cachedWebUi = startupEngine.getCompletedOrNull<WebUiControl>(
            DashboardStartupTasks.TASK_WEBUI_CONNECT,
        )
        val cachedWebUiAlive = cachedWebUi != null && BinderRpc.binderOf(cachedWebUi).isBinderAlive
        val webUiAlive = WebUiClient.isAlive()
        activeSession = null
        activeOriginPolicy = null
        if (!engineAlive) {
            engineConnector.release()
            runCatching { engineConn?.close() }.onFailure {}
            startupEngine.invalidate(DashboardStartupTasks.TASK_SUPERVISOR_ENGINE)
        }
        if (!webUiAlive) {
            WebUiClient.reconnect()
            startupEngine.invalidate(DashboardStartupTasks.TASK_WEBUI_CONNECT)
        } else if (!cachedWebUiAlive) {
            startupEngine.invalidate(DashboardStartupTasks.TASK_WEBUI_CONNECT)
        }
        if (engineAlive && webUiAlive && cachedWebUiAlive) {
            startupEngine.invalidate(DashboardStartupTasks.TASK_WEBUI_READY)
        }
    }

    private fun isUiStarted(): Boolean {
        val active = ui ?: return false
        return active.activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
    }

    private fun prepareBackendRecovery() {
        freshSessionPending = true
        hasOverlay = false
        onRestoring()
        resetBackend()
    }

    private fun onBackendRecoveryFailed(error: Exception) {
        handedOver = false
        _pageFailure.value = error
    }

    private fun onBrowserFailure(error: Exception) {
        Log.e(TAG, "Dashboard page failed", error)
        if (!handedOver && bridge?.fail(error) == true) return
        val recoveringDeadBackend = backendRecovery.hasPendingOrActiveRecovery ||
            activeSession?.isAlive() == false
        if (handedOver && recoveringDeadBackend) {
            backendRecovery.scheduleRecovery()
            return
        }
        bridge?.fail(error)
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

    private fun onReadClipboard(): String =
        DashboardShellActions.readClipboard(ui?.activity ?: ProcessContext.application)

    private fun onWriteClipboard(text: String) {
        DashboardShellActions.writeClipboard(ui?.activity ?: ProcessContext.application, text)
    }

    private fun onOpenExternalUrl(url: String) {
        val activity = ui?.activity ?: return
        DashboardShellActions.openExternalUrl(activity, url)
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

    private companion object {
        const val TAG = "DashboardHost"
        const val LOOPBACK_SCHEME = "http"
        const val LOOPBACK_HOST = "127.0.0.1"
    }
}

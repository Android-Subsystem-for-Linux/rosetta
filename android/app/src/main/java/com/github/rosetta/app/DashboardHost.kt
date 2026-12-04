package com.github.rosetta.app

import android.graphics.Bitmap
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.lifecycle.Lifecycle
import com.github.rosetta.app.di.ProcessScope
import com.github.rosetta.startup.StartupEngine
import javax.inject.Inject
import javax.inject.Singleton
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mozilla.geckoview.BasicSelectionActionDelegate
import org.mozilla.geckoview.GeckoResult
import org.mozilla.geckoview.GeckoRuntime
import org.mozilla.geckoview.GeckoView
import org.mozilla.geckoview.WebExtension

/**
 * Process-scoped UI coordinator bridging [MainActivity] and the [StartupEngine]-orchestrated
 * dashboard runtime (`GeckoRuntime`, `DashboardBrowser`, `DashboardBridge`, `ArcaneBootstrap`).
 */
@Singleton
class DashboardHost @Inject constructor(
    private val startupEngine: StartupEngine,
    @ProcessScope private val processScope: CoroutineScope,
) {
    /** Activity-scoped UI callbacks attached while [MainActivity] is alive. */
    class UiHost(
        val activity: ComponentActivity,
        val prompts: DashboardPrompts,
        val selection: BasicSelectionActionDelegate,
        val onBackStack: (canGoBack: Boolean) -> Unit,
        val onPageFailed: (Exception) -> Unit,
        val onRestoring: () -> Unit,
        val onPainted: () -> Unit,
        val onScheme: (dark: Boolean) -> Unit,
        val onOpenDisplay: (
            containerId: String,
            containerName: String,
            dark: Boolean,
            oled: Boolean,
        ) -> Unit,
    )

    private val mainScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var ui: UiHost? = null
    private var pendingView: GeckoView? = null
    private var browser: DashboardBrowser? = null
    private var activeSession: ArcaneBootstrap.Session? = null
    private var bridge: DashboardBridge? = null
    private var freshSessionPending = false
    private var pendingPageFailure: Exception? = null
    private var insetCss: Map<String, String> = emptyMap()
    private var hingeCss: Map<String, String> = emptyMap()
    private var posture = "flat"

    var page: DashboardBridge.Frame? = null
        private set

    var pageDark: Boolean = false
        private set

    private var handedOver = false

    val isReady: Boolean
        get() {
            val activeBrowser = browser ?: return false
            return handedOver && page != null &&
                (activeBrowser.isShowing || activeBrowser.hasRestorePending) &&
                activeSession?.isAlive() == true
        }

    val canGoBack: Boolean
        get() = browser?.canGoBack == true

    /** Called on the main thread by [DashboardStartupTasks.warmDashboardBrowser]. */
    internal fun createBrowser(runtime: GeckoRuntime): DashboardBrowser {
        browser?.let { return it }
        val created = DashboardBrowser(
            runtime = runtime,
            onBackStack = ::onBackStack,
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
                    selection = active.selection,
                ),
            )
        }
        pendingView?.let(created::attachView)
        return created
    }

    /** Called on the main thread by [DashboardStartupTasks.loadDashboard]. */
    internal fun loadDashboard(
        session: ArcaneBootstrap.Session,
        browser: DashboardBrowser,
        extension: WebExtension,
    ): DashboardBridge {
        activeSession = session
        val nextBridge = DashboardBridge(
            scope = mainScope,
            session = session,
            viewportSize = browser::viewportSize,
            viewport = ::viewportMessage,
            onScheme = ::onPageScheme,
            onOpenDisplay = ::onOpenDisplay,
        )
        bridge = nextBridge
        val fresh = freshSessionPending
        freshSessionPending = false
        browser.load(session.landingUrl, nextBridge, extension, freshSession = fresh)
        return nextBridge
    }

    fun attachUi(next: UiHost) {
        ui = next
        browser?.attachActivity(
            DashboardBrowser.ActivityHost(
                activity = next.activity,
                prompts = next.prompts,
                selection = next.selection,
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

    fun attachView(view: GeckoView) {
        pendingView = view
        browser?.attachView(view)
    }

    fun detachView(view: GeckoView) {
        if (pendingView === view) pendingView = null
        browser?.detachView(view)
    }

    fun capturePixels(): GeckoResult<Bitmap>? = browser?.capturePixels()

    fun focusForAccessibility() {
        browser?.focusForAccessibility()
    }

    fun focusTitle() {
        bridge?.focusTitle()
    }

    fun goBack() {
        browser?.goBack()
    }

    fun updateViewport(
        insets: Map<String, String> = insetCss,
        hinge: Map<String, String> = hingeCss,
        posture: String = this.posture,
    ) {
        insetCss = insets
        hingeCss = hinge
        this.posture = posture
        bridge?.post(viewportMessage())
    }

    fun markHandedOver(frame: DashboardBridge.Frame) {
        page = frame
        pageDark = frame.dark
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

    /** Invalidates only the affected startup subgraph and requests a fresh session on reload. */
    fun retry() {
        freshSessionPending = true
        pendingPageFailure = null
        handedOver = false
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

    private fun onBackStack(value: Boolean) {
        ui?.onBackStack?.invoke(value)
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

    private fun onPageScheme(dark: Boolean) {
        pageDark = dark
        ui?.onScheme?.invoke(dark)
    }

    private fun onOpenDisplay(
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        ui?.onOpenDisplay?.invoke(containerId, containerName, dark, oled)
    }

    /** Safe-area and hinge CSS variables; Gecko's own env() insets omit the system bars below API 30. */
    private fun viewportMessage(): JSONObject = JSONObject()
        .put("type", "viewport")
        .put("properties", JSONObject(insetCss + hingeCss))
        .put("posture", posture)

    private companion object {
        const val TAG = "DashboardHost"
    }
}

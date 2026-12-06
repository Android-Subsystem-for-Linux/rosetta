package com.github.rosetta.app

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.res.Configuration
import android.graphics.Bitmap
import android.util.Log
import android.view.View
import androidx.activity.ComponentActivity
import androidx.compose.ui.unit.IntSize
import androidx.core.net.toUri
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import org.mozilla.geckoview.AllowOrDeny
import org.mozilla.geckoview.BasicSelectionActionDelegate
import org.mozilla.geckoview.GeckoResult
import org.mozilla.geckoview.GeckoRuntime
import org.mozilla.geckoview.GeckoRuntimeSettings
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoSession.NavigationDelegate.LoadRequest
import org.mozilla.geckoview.GeckoView
import org.mozilla.geckoview.WebExtension
import org.mozilla.geckoview.WebRequestError
import org.mozilla.geckoview.WebResponse

/**
 * Process-scoped GeckoView engine host: owns the active [GeckoSession] across [MainActivity]
 * lifecycles while [GeckoView] instances and Activity-scoped delegates attach and detach with UI.
 */
class DashboardBrowser(
    private val runtime: GeckoRuntime,
    private val onBackStack: (canGoBack: Boolean) -> Unit,
    private val onFailed: (Exception) -> Unit,
    private val onRestoring: () -> Unit,
    private val onPainted: () -> Unit,
) : GeckoSession.NavigationDelegate,
    GeckoSession.ContentDelegate,
    GeckoSession.ProgressDelegate,
    DefaultLifecycleObserver {
    /** Activity-bound delegates attached while [MainActivity] is alive. */
    class ActivityHost(
        val activity: ComponentActivity,
        val prompts: DashboardPrompts,
        val selection: BasicSelectionActionDelegate,
    )

    private val origin = ArcaneBootstrap.ARCANE_ORIGIN.toUri()
    private var host: ActivityHost? = null
    private var attachedView: GeckoView? = null
    private var extension: WebExtension? = null
    private var session: GeckoSession? = null
    private var bridge: DashboardBridge? = null
    private var state: GeckoSession.SessionState? = null
    private var stage = Stage.Blank
    private var restorePending = false
    private var canGoBackState = false

    private val layoutListener = View.OnLayoutChangeListener { _, left, _, right, _, _, _, _, _ ->
        if (right > left) bridge?.onViewportReady()
    }

    /** [Blank] is the warmed-up session, [Loading] a requested document that has not painted. */
    private enum class Stage { Blank, Loading, Showing }

    val isShowing: Boolean
        get() = stage == Stage.Showing

    val hasRestorePending: Boolean
        get() = restorePending

    val canGoBack: Boolean
        get() = canGoBackState

    init {
        // Open the warmed session immediately in parallel with built-in extension installation so
        // Gecko's GPU process and chrome startup do not wait on XPI scanning.
        openSession()
    }

    /** Syncs dark mode and system locale changes into the process-lived [GeckoRuntime]. */
    fun syncConfiguration(configuration: Configuration) {
        runtime.configurationChanged(configuration)
        runtime.settings.locales = null
    }

    /** Binds [MainActivity]-scoped delegates without disturbing the running [GeckoSession]. */
    fun attachActivity(next: ActivityHost) {
        host?.let { detachActivity(it.activity) }
        host = next
        syncConfiguration(next.activity.resources.configuration)
        next.activity.lifecycle.addObserver(this)
        session?.let { current ->
            current.promptDelegate = next.prompts
            current.selectionActionDelegate = next.selection
        }
        onBackStack(canGoBackState)
        if (restorePending &&
            next.activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        ) {
            restore()
        }
    }

    /** Detaches [MainActivity] references and releases the view surface while keeping the session. */
    fun detachActivity(activity: ComponentActivity) {
        val current = host ?: return
        if (current.activity !== activity) return
        activity.lifecycle.removeObserver(this)
        attachedView?.let(::detachView)
        session?.let { active ->
            active.promptDelegate = null
            active.selectionActionDelegate = null
        }
        host = null
    }

    /** Binds the [GeckoView] instantiated by Compose's `AndroidView` to the active session. */
    fun attachView(view: GeckoView) {
        attachedView?.removeOnLayoutChangeListener(layoutListener)
        attachedView = view
        view.addOnLayoutChangeListener(layoutListener)
        val current = session ?: return
        if (view.session !== current) {
            view.setSession(current)
            view.coverUntilFirstPaint(view.context.getColor(R.color.dashboard_page))
        }
        if (view.width > 0) bridge?.onViewportReady()
    }

    /** Releases the [GeckoView] when the `AndroidView` leaves composition. */
    fun detachView(view: GeckoView) {
        if (attachedView !== view) return
        view.removeOnLayoutChangeListener(layoutListener)
        view.releaseSession()
        attachedView = null
    }

    fun viewportSize(): IntSize = attachedView?.let { IntSize(it.width, it.height) } ?: IntSize.Zero

    fun capturePixels(): GeckoResult<Bitmap>? = attachedView?.capturePixels()

    fun focusForAccessibility() {
        val view = attachedView ?: return
        view.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
        view.isFocusableInTouchMode = true
        view.requestFocus()
    }

    /**
     * Loads [url] with [page] wired to [extension]. On initial startup this reuses the pre-warmed
     * blank session; pass [freshSession] = true on retry to discard prior history/state.
     */
    fun load(
        url: String,
        page: DashboardBridge,
        extension: WebExtension,
        freshSession: Boolean = false,
    ) {
        this.extension = extension
        restorePending = false
        state = null
        canGoBackState = false
        onBackStack(false)
        val current = if (freshSession) {
            openSession()
        } else {
            session?.takeIf { it.isOpen } ?: openSession()
        }
        bridge = page
        stage = Stage.Loading
        current.webExtensionController.setMessageDelegate(extension, page, NATIVE_APP)
        current.loadUri(url)
    }

    fun goBack() = checkNotNull(session).goBack()

    /**
     * Gives the view a new session. A session that lost its content process is not reopened in
     * place: the view keeps it, so it would never get a surface again and the page never paints.
     * The back stack is reset by [load], not here: a restored page keeps the one it had.
     */
    private fun openSession(): GeckoSession {
        session?.close()
        val next = GeckoSession()
        next.navigationDelegate = this
        next.contentDelegate = this
        next.progressDelegate = this
        host?.let { active ->
            next.promptDelegate = active.prompts
            next.selectionActionDelegate = active.selection
        }
        next.open(runtime)
        attachedView?.let { view ->
            view.setSession(next)
            view.coverUntilFirstPaint(view.context.getColor(R.color.dashboard_page))
        }
        session = next
        stage = Stage.Blank
        return next
    }

    override fun onCanGoBack(session: GeckoSession, canGoBack: Boolean) {
        if (session === this.session) {
            canGoBackState = canGoBack
            onBackStack(canGoBack)
        }
    }

    /**
     * Gecko serializes the session state lazily, so a page that dies before the next flush has no
     * state to restore. The page and its routes are the only things that change here, so flush at
     * each of them.
     */
    override fun onLocationChange(
        session: GeckoSession,
        url: String?,
        perms: MutableList<GeckoSession.PermissionDelegate.ContentPermission>,
        hasUserGesture: Boolean,
    ) {
        if (session === this.session && stage != Stage.Blank) session.flushSessionState()
    }

    override fun onLoadRequest(
        session: GeckoSession,
        request: LoadRequest,
    ): GeckoResult<AllowOrDeny> {
        val uri = request.uri.toUri()
        if (uri.scheme == origin.scheme && uri.host == origin.host && uri.port == origin.port) {
            if (request.target != GeckoSession.NavigationDelegate.TARGET_WINDOW_NEW) {
                return GeckoResult.allow()
            }
            session.loadUri(request.uri)
            return GeckoResult.deny()
        }
        if (uri.scheme != "http" && uri.scheme != "https") return GeckoResult.allow()
        try {
            host?.activity?.startActivity(Intent(Intent.ACTION_VIEW, uri))
        } catch (error: ActivityNotFoundException) {
            Log.w(TAG, "No application can open $uri", error)
        }
        return GeckoResult.deny()
    }

    override fun onLoadError(
        session: GeckoSession,
        uri: String?,
        error: WebRequestError,
    ): GeckoResult<String>? {
        onFailed(
            IOException("$uri: Gecko error ${error.code} (category ${error.category})", error),
        )
        return null
    }

    override fun onSessionStateChange(
        session: GeckoSession,
        sessionState: GeckoSession.SessionState,
    ) {
        // The warmed-up about:blank is not a page to come back to.
        if (session === this.session && stage != Stage.Blank) state = sessionState
    }

    override fun onFirstContentfulPaint(session: GeckoSession) {
        if (session !== this.session || stage != Stage.Loading) return
        stage = Stage.Showing
        onPainted()
    }

    /**
     * A page that is showing paints again into the surface that comes back with the activity.
     * Gecko keeps its paint status meanwhile, so only the compositor reports the new frame.
     */
    override fun onFirstComposite(session: GeckoSession) {
        if (session === this.session && stage == Stage.Showing) onPainted()
    }

    override fun onExternalResponse(session: GeckoSession, response: WebResponse) {
        host?.prompts?.save(response)
    }

    override fun onCrash(session: GeckoSession) {
        if (session === this.session && stage != Stage.Blank) {
            onFailed(IOException("The dashboard content process crashed"))
        }
    }

    /**
     * Without a crash reporter Gecko reports every death of the content process as a kill, and
     * Android reclaiming it in the background is expected. A page the user was looking at is
     * restored from its last state; one that dies before its first paint is a failure, so a page
     * that keeps dying is not reloaded in a loop.
     */
    override fun onKill(session: GeckoSession) {
        if (session !== this.session || stage == Stage.Blank) return
        if (stage == Stage.Loading) {
            onFailed(IOException("The dashboard content process exited"))
            return
        }
        val active = host
        if (active != null &&
            active.activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        ) {
            // Drop the dead session once Gecko is done dispatching its death.
            active.activity.lifecycleScope.launch(Dispatchers.Main) { restore() }
        } else {
            restorePending = true
        }
    }

    private fun restore() {
        restorePending = false
        val page = bridge ?: return
        val activeExtension = extension ?: return
        val saved = state ?: return onFailed(
            IOException("The dashboard content process exited before its page was recorded"),
        )
        onRestoring()
        val next = openSession()
        next.webExtensionController.setMessageDelegate(activeExtension, page, NATIVE_APP)
        stage = Stage.Loading
        next.restoreState(saved)
    }

    override fun onStart(owner: LifecycleOwner) {
        if (restorePending) restore()
    }

    companion object {
        private const val TAG = "DashboardBrowser"
        private const val EXTENSION_ID = "bridge@rosetta.app"
        private const val EXTENSION_LOCATION = "resource://android/assets/bridge/"
        private const val NATIVE_APP = "rosetta"

        /**
         * One runtime per process; only the UI process creates it. The dashboard only loads a
         * single localhost origin (`http://127.0.0.1:3552`) with a content-script-only built-in
         * extension, so disabling per-site isolation and the separate extension process lets the
         * warmed content process handle the page directly instead of spawning extra tab processes.
         */
        fun createRuntime(context: Context): GeckoRuntime {
            val debuggable = context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0
            val settings = GeckoRuntimeSettings.Builder()
                .remoteDebuggingEnabled(debuggable)
                .consoleOutput(debuggable)
                // The dashboard is an app surface: focusing a field or double-tapping does not zoom.
                .inputAutoZoomEnabled(false)
                .doubleTapZoomingEnabled(false)
                .fissionEnabled(false)
                .extensionsProcessEnabled(false)
                .build()
            settings.setWebContentIsolationStrategy(GeckoRuntimeSettings.STRATEGY_ISOLATE_NOTHING)
            return GeckoRuntime.create(context.applicationContext, settings).also { it.warmUp() }
        }

        suspend fun installExtension(runtime: GeckoRuntime): WebExtension {
            val result = CompletableDeferred<WebExtension>()
            // Gecko keeps an installed built-in extension's manifest until its version changes.
            runtime.webExtensionController.ensureBuiltIn(EXTENSION_LOCATION, EXTENSION_ID).accept(
                { ext ->
                    if (ext != null) {
                        result.complete(ext)
                    } else {
                        result.completeExceptionally(
                            IllegalStateException("Bridge extension $EXTENSION_ID did not install"),
                        )
                    }
                },
                { error ->
                    result.completeExceptionally(
                        error ?: IllegalStateException("Bridge extension $EXTENSION_ID failed"),
                    )
                },
            )
            return result.await()
        }
    }
}

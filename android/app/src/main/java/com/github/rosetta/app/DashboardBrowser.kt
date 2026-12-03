package com.github.rosetta.app

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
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
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import org.mozilla.geckoview.AllowOrDeny
import org.mozilla.geckoview.BasicSelectionActionDelegate
import org.mozilla.geckoview.GeckoResult
import org.mozilla.geckoview.GeckoRuntime
import org.mozilla.geckoview.GeckoRuntimeSettings
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoSession.NavigationDelegate.LoadRequest
import org.mozilla.geckoview.GeckoView
import org.mozilla.geckoview.GeckoWebExecutor
import org.mozilla.geckoview.WebExtension
import org.mozilla.geckoview.WebRequestError
import org.mozilla.geckoview.WebResponse

/**
 * Hosts the dashboard in a Compose-embedded GeckoView: the bridge extension and one session per
 * opened document.
 */
internal class DashboardBrowser(
    private val activity: ComponentActivity,
    private val onBackStack: (canGoBack: Boolean) -> Unit,
    private val onFailed: (Exception) -> Unit,
    private val onRestoring: () -> Unit,
    private val onPainted: () -> Unit,
) : GeckoSession.NavigationDelegate,
    GeckoSession.ContentDelegate,
    GeckoSession.ProgressDelegate,
    DefaultLifecycleObserver {
    private val runtime = runtime(activity.applicationContext)
    val executor = GeckoWebExecutor(runtime)
    val prompts = DashboardPrompts(activity)
    private val selection = BasicSelectionActionDelegate(activity)
    private val origin = ArcaneBootstrap.ARCANE_ORIGIN.toUri()
    private var attachedView: GeckoView? = null
    private var extension: WebExtension? = null
    private var session: GeckoSession? = null
    private var bridge: DashboardBridge? = null
    private var state: GeckoSession.SessionState? = null
    private var stage = Stage.Blank
    private var restorePending = false

    /** [Blank] is the warmed-up session, [Loading] a requested document that has not painted. */
    private enum class Stage { Blank, Loading, Showing }

    init {
        activity.lifecycle.addObserver(this)
    }

    /** Binds the [GeckoView] instantiated by Compose's `AndroidView` to the active session. */
    fun attachView(view: GeckoView) {
        attachedView = view
        val current = session ?: return
        if (view.session !== current) {
            view.setSession(current)
            view.coverUntilFirstPaint(activity.getColor(R.color.dashboard_page))
        }
    }

    /** Releases the [GeckoView] when the `AndroidView` leaves composition. */
    fun detachView(view: GeckoView) {
        if (attachedView !== view) return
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

    /** Installs the bridge extension and opens a fresh session; the page loads with [load]. */
    suspend fun prepare() {
        if (extension == null) {
            // Gecko keeps an installed built-in extension's manifest until its version changes.
            extension = checkNotNull(
                runtime.webExtensionController.ensureBuiltIn(EXTENSION_LOCATION, EXTENSION_ID)
                    .await(),
            ) { "Bridge extension $EXTENSION_ID did not install" }
        }
        bridge = null
        state = null
        restorePending = false
        openSession()
        onBackStack(false)
    }

    /**
     * Gives the view a new session. A session that lost its content process is not reopened in
     * place: the view keeps it, so it would never get a surface again and the page never paints.
     * The back stack is reset by [prepare], not here: a restored page keeps the one it had.
     */
    private fun openSession(): GeckoSession {
        session?.close()
        val next = GeckoSession()
        next.navigationDelegate = this
        next.contentDelegate = this
        next.progressDelegate = this
        next.promptDelegate = prompts
        next.selectionActionDelegate = selection
        next.open(runtime)
        attachedView?.let { view ->
            view.setSession(next)
            view.coverUntilFirstPaint(activity.getColor(R.color.dashboard_page))
        }
        session = next
        stage = Stage.Blank
        return next
    }

    fun load(url: String, page: DashboardBridge) {
        val current = checkNotNull(session) { "Dashboard session is not prepared" }
            .takeIf { it.isOpen } ?: openSession()
        restorePending = false
        bridge = page
        stage = Stage.Loading
        current.webExtensionController.setMessageDelegate(checkNotNull(extension), page, NATIVE_APP)
        current.loadUri(url)
    }

    fun goBack() = checkNotNull(session).goBack()

    fun close() {
        activity.lifecycle.removeObserver(this)
        attachedView?.releaseSession()
        attachedView = null
        session?.close()
        session = null
        bridge = null
    }

    override fun onCanGoBack(session: GeckoSession, canGoBack: Boolean) {
        if (session === this.session) onBackStack(canGoBack)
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
            activity.startActivity(Intent(Intent.ACTION_VIEW, uri))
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
        onFailed(IOException("$uri: Gecko error ${error.code} (category ${error.category})", error))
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

    override fun onExternalResponse(session: GeckoSession, response: WebResponse) =
        prompts.save(response)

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
        if (activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) {
            // Drop the dead session once Gecko is done dispatching its death.
            val view = attachedView
            if (view != null) {
                view.post { restore() }
            } else {
                activity.lifecycleScope.launch(Dispatchers.Main) { restore() }
            }
        } else {
            restorePending = true
        }
    }

    private fun restore() {
        restorePending = false
        // A view torn down after the kill was posted has no page to restore into.
        val page = bridge ?: return
        val saved = state ?: return onFailed(
            IOException("The dashboard content process exited before its page was recorded"),
        )
        onRestoring()
        val next = openSession()
        next.webExtensionController.setMessageDelegate(checkNotNull(extension), page, NATIVE_APP)
        stage = Stage.Loading
        next.restoreState(saved)
    }

    override fun onStart(owner: LifecycleOwner) {
        if (restorePending) restore()
    }

    private companion object {
        const val TAG = "DashboardBrowser"
        const val EXTENSION_ID = "bridge@rosetta.app"
        const val EXTENSION_LOCATION = "resource://android/assets/bridge/"
        const val NATIVE_APP = "rosetta"

        private var shared: GeckoRuntime? = null

        /**
         * One runtime per process; only the UI process creates it. Gecko reads the night mode and
         * the Accept-Language list from the system only when it starts, so an activity recreated
         * for a new configuration hands that configuration to the runtime it outlived.
         */
        fun runtime(context: Context): GeckoRuntime = shared?.also {
            it.configurationChanged(context.resources.configuration)
            it.settings.locales = null
        } ?: run {
            val debuggable = context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0
            val settings = GeckoRuntimeSettings.Builder()
                .remoteDebuggingEnabled(debuggable)
                .consoleOutput(debuggable)
                // The dashboard is an app surface: focusing a field or double-tapping does not zoom.
                .inputAutoZoomEnabled(false)
                .doubleTapZoomingEnabled(false)
                .build()
            GeckoRuntime.create(context, settings).also {
                it.warmUp()
                shared = it
            }
        }

        suspend fun <T> GeckoResult<T>.await(): T? = suspendCancellableCoroutine { continuation ->
            accept({
                continuation.resume(it)
            }, { continuation.resumeWithException(checkNotNull(it)) })
        }
    }
}

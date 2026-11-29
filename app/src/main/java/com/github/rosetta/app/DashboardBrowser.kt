package com.github.rosetta.app

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.core.net.toUri
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import java.io.IOException
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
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

/** Hosts the dashboard in GeckoView: the bridge extension and one session per opened document. */
internal class DashboardBrowser(
    private val activity: ComponentActivity,
    private val onBackStack: (canGoBack: Boolean) -> Unit,
    private val onFailed: (Exception) -> Unit,
) : GeckoSession.NavigationDelegate,
    GeckoSession.ContentDelegate,
    GeckoSession.ProgressDelegate,
    DefaultLifecycleObserver {
    val view = GeckoView(activity)
    private val runtime = runtime(activity.applicationContext)
    val executor = GeckoWebExecutor(runtime)
    private val prompts = DashboardPrompts(activity)
    private val selection = BasicSelectionActionDelegate(activity)
    private val origin = ArcaneBootstrap.ARCANE_ORIGIN.toUri()
    private var extension: WebExtension? = null
    private var session: GeckoSession? = null
    private var bridge: DashboardBridge? = null
    private var state: GeckoSession.SessionState? = null
    private var restorePending = false

    init {
        activity.lifecycle.addObserver(this)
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
    }

    /**
     * Gives the view a new session. A session that lost its content process is not reopened in
     * place: the view keeps it, so it would never get a surface again and the page never paints.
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
        view.setSession(next)
        view.coverUntilFirstPaint(activity.getColor(R.color.dashboard_page))
        session = next
        onBackStack(false)
        return next
    }

    fun load(url: String, page: DashboardBridge) {
        val current = checkNotNull(session) { "Dashboard session is not prepared" }
            .takeIf { it.isOpen } ?: openSession()
        restorePending = false
        bridge = page
        current.webExtensionController.setMessageDelegate(checkNotNull(extension), page, NATIVE_APP)
        current.loadUri(url)
    }

    fun goBack() = checkNotNull(session).goBack()

    fun close() {
        activity.lifecycle.removeObserver(this)
        session?.close()
        session = null
    }

    override fun onCanGoBack(session: GeckoSession, canGoBack: Boolean) {
        if (session === this.session) onBackStack(canGoBack)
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
        state = sessionState
    }

    override fun onExternalResponse(session: GeckoSession, response: WebResponse) =
        prompts.save(response)

    override fun onCrash(session: GeckoSession) {
        if (showsPage(session)) onFailed(IOException("The dashboard content process crashed"))
    }

    /**
     * Without a crash reporter Gecko reports every death of the content process as a kill. In the
     * background it is Android reclaiming memory, and the page comes back where it was when the
     * activity returns; in front it is a failure, so a page that keeps crashing is not reloaded.
     */
    override fun onKill(session: GeckoSession) {
        if (!showsPage(session)) return
        if (activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) {
            onFailed(IOException("The dashboard content process exited"))
        } else {
            restorePending = true
        }
    }

    /** Before [load] the session holds a warmed-up blank document; [load] replaces it if it died. */
    private fun showsPage(session: GeckoSession) = session === this.session && bridge != null

    override fun onStart(owner: LifecycleOwner) {
        if (!restorePending) return
        restorePending = false
        val saved = state
            ?: return onFailed(
                IOException("The dashboard content process was reclaimed before the page loaded"),
            )
        val page = checkNotNull(bridge)
        val next = openSession()
        next.webExtensionController.setMessageDelegate(checkNotNull(extension), page, NATIVE_APP)
        next.restoreState(saved)
    }

    private companion object {
        const val TAG = "DashboardBrowser"
        const val EXTENSION_ID = "bridge@rosetta.app"
        const val EXTENSION_LOCATION = "resource://android/assets/bridge/"
        const val NATIVE_APP = "rosetta"

        private var shared: GeckoRuntime? = null

        /** One runtime per process; only the UI process creates it. */
        fun runtime(context: Context): GeckoRuntime = shared ?: run {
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

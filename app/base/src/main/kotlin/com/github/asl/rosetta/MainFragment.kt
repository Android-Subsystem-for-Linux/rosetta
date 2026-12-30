package com.github.asl.rosetta

import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.ComposeView
import androidx.compose.ui.platform.ViewCompositionStrategy
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsAnimationCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.updatePadding
import androidx.fragment.app.Fragment
import androidx.fragment.app.FragmentActivity
import androidx.fragment.app.commitNow
import androidx.fragment.app.viewModels
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.github.asl.foundation.split.ApkServiceLoader
import com.github.asl.foundation.split.FeatureNotInstalledException
import com.github.asl.rosetta.dashboard.DashboardHost
import com.github.asl.rosetta.dashboard.DashboardScreen
import com.github.asl.rosetta.dashboard.DashboardShellActions
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.rosetta.ui.theme.RosettaTheme
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

/**
 * Root UI Fragment hosted identically by [MainShellActivity] (`base`) and `DisplayShellActivity`
 * (`split_graphics`). Owns [MainViewModel], the persistent WebView `FrameLayout`, transparent
 * Compose overlay, and optional delegation to [DisplayShellExtension] supplied through
 * [MainShellHost].
 */
@AndroidEntryPoint
class MainFragment : Fragment() {
    @Inject lateinit var shell: MainShellHost

    @Inject lateinit var windowEvents: ActivityWindowEvents

    @Inject lateinit var host: DashboardHost

    @Inject lateinit var dashboard: DashboardScreen

    @Inject lateinit var bars: WindowSystemBars

    private val model by viewModels<MainViewModel>()

    private var dashboardContainer: FrameLayout? = null
    private var imeController: ImePaddingController? = null

    val isDashboardReady: Boolean get() = host.isReady

    override fun onCreateView(
        inflater: LayoutInflater,
        container: ViewGroup?,
        savedInstanceState: Bundle?,
    ): View {
        val context = requireContext()
        val fill = FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        )
        val root = FrameLayout(context).apply {
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        // Layer 1 (above any native display surface): permanently mounted WebView host so Display
        // enter/exit never detaches or reloads Dashboard, and View.INVISIBLE lets unconsumed
        // ComposeView touches fall straight through to the native display input engine.
        val webContainer = FrameLayout(context).apply {
            layoutParams = FrameLayout.LayoutParams(fill)
        }
        dashboardContainer = webContainer
        root.addView(webContainer)

        // Layer 2 (top): transparent Compose overlay for Launch/Restore, Display HUD, and
        // transitions.
        val compose = ComposeView(context).apply {
            layoutParams = FrameLayout.LayoutParams(fill)
            setViewCompositionStrategy(
                ViewCompositionStrategy.DisposeOnViewTreeLifecycleDestroyed,
            )
            setContent { Content(webContainer) }
        }
        root.addView(compose)
        return root
    }

    override fun onViewCreated(view: View, savedInstanceState: Bundle?) {
        super.onViewCreated(view, savedInstanceState)
        val webContainer = checkNotNull(dashboardContainer)
        bars.enableTransparentEdgeToEdge()
        dashboard.start(onRequestOpenDisplay = ::openDisplay)
        webContainer.setBackgroundColor(
            resolveContainerPageColor(
                host.surfaceState.value,
                DashboardShellActions.isNightMode(requireContext()),
            ),
        )
        host.attachContainer(webContainer)
        installWebContainerImeInsets(webContainer)
        windowEvents.addOnWindowFocusChangedListener(viewLifecycleOwner, ::onWindowFocusChanged)
        shell.displayExtension?.syncSurfaceActive(model.display.value != null)
        for (contributor in ApkServiceLoader.load(MainFragmentContributor::class.java)) {
            contributor.onAttach(viewLifecycleOwner, displayRouter)
        }
    }

    override fun onDestroyView() {
        shell.displayExtension?.dispose()
        host.setPaused(false)
        imeController?.reset()
        imeController = null
        dashboardContainer?.let { container ->
            // Clear animation callback first so ViewCompat API <30 cleanup does not re-attach
            // Impl21's tag listener when removing the OnApplyWindowInsetsListener.
            ViewCompat.setWindowInsetsAnimationCallback(container, null)
            ViewCompat.setOnApplyWindowInsetsListener(container, null)
            host.detachContainer(container)
        }
        dashboardContainer = null
        super.onDestroyView()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        host.onConfigurationChanged(newConfig)
        if (model.display.value == null && shell.displayExtension?.isTransitionBusy != true) {
            dashboard.syncSystemBars()
        }
    }

    private fun onWindowFocusChanged(hasFocus: Boolean) {
        if (hasFocus &&
            model.display.value == null &&
            shell.displayExtension?.isTransitionBusy != true
        ) {
            dashboard.syncSystemBars()
        }
    }

    private val displayRouter = object : MainFragmentContributor.DisplayRouter {
        override suspend fun openImmediate(containerId: String, containerName: String) {
            val id = containerId.trim()
            require(id.isNotEmpty()) { "display open 缺少 container_id" }
            val ext = shell.displayExtension ?: throw FeatureNotInstalledException(
                featureId = "graphics",
                annotation = "dev.asl.graphics",
            )
            val surface = host.surfaceState.value
            ext.openImmediate(model, id, containerName.trim(), surface.dark, surface.oled)
        }

        override suspend fun closeImmediate() {
            shell.displayExtension?.closeImmediate(model, host.surfaceState.value.dark)
        }
    }

    @Composable
    private fun Content(webContainer: FrameLayout) {
        val active by model.display.collectAsStateWithLifecycle()
        val surface by host.surfaceState.collectAsStateWithLifecycle()
        val systemDark = isSystemInDarkTheme()
        val ext = shell.displayExtension
        val showingDisplay = ext != null && active != null && !dashboard.launching
        val isExiting = ext?.isExiting == true
        val isCoveringEnter = ext?.isCoveringEnter == true

        LaunchedEffect(showingDisplay) {
            imeController?.setShowingDisplay(showingDisplay)
        }

        LaunchedEffect(surface.schemeKnown, surface.dark, surface.oled, systemDark) {
            webContainer.setBackgroundColor(resolveContainerPageColor(surface, systemDark))
        }

        LaunchedEffect(showingDisplay, isExiting) {
            if (!isExiting) {
                webContainer.visibility = if (showingDisplay) View.INVISIBLE else View.VISIBLE
            }
        }

        val pauseWeb = showingDisplay && !isExiting && !isCoveringEnter
        LaunchedEffect(pauseWeb) {
            host.setPaused(pauseWeb)
        }

        Box(Modifier.fillMaxSize()) {
            dashboard.Content(covered = showingDisplay)
            ext?.Content(
                active = active,
                showingDisplay = showingDisplay,
                model = model,
                webContainer = webContainer,
            )
        }
    }

    private fun installWebContainerImeInsets(webContainer: FrameLayout) {
        val controller = ImePaddingController(
            applyBottomPadding = { targetBottom ->
                if (webContainer.paddingBottom != targetBottom) {
                    webContainer.updatePadding(bottom = targetBottom)
                }
            },
            postApi30PrepareTimeout = { runnable ->
                webContainer.removeCallbacks(runnable)
                webContainer.post(runnable)
            },
            cancelApi30PrepareTimeout = { runnable ->
                webContainer.removeCallbacks(runnable)
            },
        )
        imeController = controller
        ViewCompat.setOnApplyWindowInsetsListener(webContainer) { _, insets ->
            controller.onApplyImeBottom(insets.getInsets(WindowInsetsCompat.Type.ime()).bottom)
            consumeImeInsets(insets)
        }
        ViewCompat.setWindowInsetsAnimationCallback(
            webContainer,
            object : WindowInsetsAnimationCompat.Callback(DISPATCH_MODE_CONTINUE_ON_SUBTREE) {
                override fun onPrepare(animation: WindowInsetsAnimationCompat) {
                    controller.onPrepare(animation.typeMask)
                }

                override fun onStart(
                    animation: WindowInsetsAnimationCompat,
                    bounds: WindowInsetsAnimationCompat.BoundsCompat,
                ): WindowInsetsAnimationCompat.BoundsCompat {
                    controller.onStart(animation.typeMask, animation.durationMillis)
                    return bounds
                }

                override fun onProgress(
                    insets: WindowInsetsCompat,
                    runningAnimations: MutableList<WindowInsetsAnimationCompat>,
                ): WindowInsetsCompat = consumeImeInsets(insets)

                override fun onEnd(animation: WindowInsetsAnimationCompat) {
                    controller.onEnd(animation.typeMask)
                }
            },
        )
        ViewCompat.requestApplyInsets(webContainer)
    }

    private fun resolveContainerPageColor(
        surface: DashboardHost.BrowserSurfaceState,
        systemDark: Boolean,
    ): Int {
        val dark = if (surface.schemeKnown) surface.dark else systemDark
        val oled = surface.schemeKnown && surface.oled
        return RosettaTheme.tokensFor(dark = dark, oled = oled).page.toArgb()
    }

    /**
     * Holds `webContainer` bottom padding steady across active IME slide animations (`onPrepare`
     * to `onEnd`) and applies the settled IME height once when the animation finishes (or
     * immediately on non-animated dispatches), while clearing padding whenever native Display is
     * visible.
     */
    internal class ImePaddingController(
        private val applyBottomPadding: (Int) -> Unit,
        private val postApi30PrepareTimeout: (Runnable) -> Unit = {},
        private val cancelApi30PrepareTimeout: (Runnable) -> Unit = {},
        private val sdkInt: Int = Build.VERSION.SDK_INT,
    ) {
        private var imeBottomPx = 0
        private var showingDisplay = false
        private var imePrepared = false
        private var runningImeAnimations = 0
        private var appliedBottomPx = 0

        // API 30 can dispatch onPrepare without a matching onStart/onEnd; recover on next frame.
        private val api30Fallback = Runnable {
            if (imePrepared) {
                imePrepared = false
                if (runningImeAnimations == 0) {
                    sync()
                }
            }
        }

        val isImeAnimating: Boolean
            get() = imePrepared || runningImeAnimations > 0

        fun onPrepare(typeMask: Int) {
            if (typeMask and WindowInsetsCompat.Type.ime() == 0) return
            imePrepared = true
        }

        fun onStart(typeMask: Int, durationMillis: Long) {
            if (typeMask and WindowInsetsCompat.Type.ime() == 0) return
            imePrepared = false
            cancelApi30PrepareTimeout(api30Fallback)
            if (durationMillis != 0L) {
                runningImeAnimations++
            }
        }

        fun onEnd(typeMask: Int) {
            if (typeMask and WindowInsetsCompat.Type.ime() == 0) return
            imePrepared = false
            cancelApi30PrepareTimeout(api30Fallback)
            if (runningImeAnimations > 0) {
                runningImeAnimations--
            }
            if (runningImeAnimations == 0) {
                sync()
            }
        }

        fun onApplyImeBottom(bottomPx: Int) {
            imeBottomPx = bottomPx.coerceAtLeast(0)
            if (imePrepared && sdkInt == Build.VERSION_CODES.R) {
                postApi30PrepareTimeout(api30Fallback)
                return
            }
            if (!isImeAnimating) {
                sync()
            }
        }

        fun setShowingDisplay(showing: Boolean) {
            if (showingDisplay == showing) return
            showingDisplay = showing
            if (showing || !isImeAnimating) {
                sync()
            }
        }

        fun reset() {
            cancelApi30PrepareTimeout(api30Fallback)
            imeBottomPx = 0
            showingDisplay = false
            imePrepared = false
            runningImeAnimations = 0
            appliedBottomPx = 0
        }

        private fun sync() {
            val targetBottom = if (!showingDisplay && imeBottomPx > 0) imeBottomPx else 0
            if (appliedBottomPx != targetBottom) {
                appliedBottomPx = targetBottom
                applyBottomPadding(targetBottom)
            }
        }
    }

    private fun openDisplay(
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        val ext = shell.displayExtension ?: throw FeatureNotInstalledException(
            featureId = "graphics",
            annotation = "dev.asl.graphics",
        )
        ext.open(model, containerId, containerName, dark, oled)
    }

    companion object {
        private const val TAG = "rosetta.main"

        /**
         * Strips [WindowInsetsCompat.Type.ime] before insets reach the child `WebView`, keeping
         * `systemBars` and `displayCutout` intact and leaving sibling views (such as `ComposeView`
         * running `DashboardViewport`) unaffected.
         */
        internal fun consumeImeInsets(insets: WindowInsetsCompat): WindowInsetsCompat {
            val builder = WindowInsetsCompat.Builder(insets)
            consumeImeInsets(
                setInsets = { typeMask, value -> builder.setInsets(typeMask, value) },
                setVisible = { typeMask, visible -> builder.setVisible(typeMask, visible) },
            )
            return builder.build()
        }

        internal inline fun consumeImeInsets(
            setInsets: (typeMask: Int, value: Insets) -> Unit,
            setVisible: (typeMask: Int, visible: Boolean) -> Unit,
        ) {
            setInsets(WindowInsetsCompat.Type.ime(), Insets.NONE)
            setVisible(WindowInsetsCompat.Type.ime(), false)
        }

        /**
         * Mounts a fixed-ID container (`R.id.main_fragment_container`) inside [root] when [root]
         * uses a dynamic ID (such as `GameActivity.contentViewId`), and synchronously commits
         * [MainFragment] on cold start so `SplashScreen` handoff runs before the first frame.
         */
        fun install(activity: FragmentActivity, root: FrameLayout) {
            if (root.id != R.id.main_fragment_container) {
                val container = FrameLayout(activity).apply {
                    id = R.id.main_fragment_container
                    layoutParams = FrameLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT,
                        ViewGroup.LayoutParams.MATCH_PARENT,
                    )
                }
                root.addView(container)
            }
            val fm = activity.supportFragmentManager
            if (fm.findFragmentByTag(TAG) == null) {
                fm.commitNow {
                    add(R.id.main_fragment_container, MainFragment(), TAG)
                }
            }
        }
    }
}

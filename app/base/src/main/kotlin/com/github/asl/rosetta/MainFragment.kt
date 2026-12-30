package com.github.asl.rosetta

import android.content.res.Configuration
import android.os.Bundle
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.ComposeView
import androidx.compose.ui.platform.ViewCompositionStrategy
import androidx.core.view.ViewCompat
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
    private var imeBottomPx = 0
    private var showingDisplay = false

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
        host.attachContainer(webContainer)
        ViewCompat.setOnApplyWindowInsetsListener(webContainer) { _, insets ->
            imeBottomPx = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
            syncWebContainerImePadding()
            insets
        }
        ViewCompat.requestApplyInsets(webContainer)
        windowEvents.addOnWindowFocusChangedListener(viewLifecycleOwner, ::onWindowFocusChanged)
        shell.displayExtension?.syncSurfaceActive(model.display.value != null)
        for (contributor in ApkServiceLoader.load(MainFragmentContributor::class.java)) {
            contributor.onAttach(viewLifecycleOwner, displayRouter)
        }
    }

    override fun onDestroyView() {
        shell.displayExtension?.dispose()
        host.setPaused(false)
        dashboardContainer?.let { container ->
            ViewCompat.setOnApplyWindowInsetsListener(container, null)
            host.detachContainer(container)
        }
        dashboardContainer = null
        imeBottomPx = 0
        showingDisplay = false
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
        val ext = shell.displayExtension
        val showingDisplay = ext != null && active != null && !dashboard.launching
        val isExiting = ext?.isExiting == true
        val isCoveringEnter = ext?.isCoveringEnter == true

        LaunchedEffect(showingDisplay) {
            this@MainFragment.showingDisplay = showingDisplay
            syncWebContainerImePadding()
        }

        LaunchedEffect(showingDisplay, isExiting, surface.dark, surface.oled) {
            val pageColor = RosettaTheme.tokensFor(surface.dark, surface.oled).page.toArgb()
            webContainer.setBackgroundColor(pageColor)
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

    private fun syncWebContainerImePadding() {
        val webContainer = dashboardContainer ?: return
        val targetBottom = if (!showingDisplay && imeBottomPx > 0) imeBottomPx else 0
        if (webContainer.paddingBottom != targetBottom) {
            webContainer.updatePadding(bottom = targetBottom)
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

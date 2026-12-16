package com.github.rosetta.app

import android.content.res.Configuration
import android.view.Surface
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.ComposeView
import androidx.core.splashscreen.SplashScreen
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.app.dashboard.DashboardHost
import com.github.rosetta.app.dashboard.DashboardScreen
import com.github.rosetta.app.dashboard.launch.DashboardSnapshot
import com.github.rosetta.app.display.DisplayController
import com.github.rosetta.app.display.DisplayScreen
import com.github.rosetta.app.display.DisplayTransitionHost
import com.github.rosetta.app.ui.WindowSystemBars
import com.github.rosetta.app.ui.theme.RosettaTheme
import com.github.rosetta.devtools.DevToolsExtensions
import com.github.rosetta.devtools.DisplayExtension
import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject
import kotlinx.coroutines.flow.MutableStateFlow

/**
 * Activity-scoped root coordinator owning the three-layer `GameActivity` view hierarchy
 * (`mSurfaceView` → persistent WebView `FrameLayout` → transparent Compose overlay), lifecycle
 * cleanup, and routing between Dashboard and full-screen KMS Display.
 */
@ActivityScoped
class MainStage @Inject constructor(
    private val activity: ComponentActivity,
    private val host: DashboardHost,
    private val dashboard: DashboardScreen,
    private val snapshot: DashboardSnapshot,
    private val bars: WindowSystemBars,
    private val transitions: DisplayTransitionHost,
) : DefaultLifecycleObserver {
    private val surfaceFlow = MutableStateFlow<DisplayController.SurfaceSlot?>(null)
    private var model: MainViewModel? = null
    private var gameSurface: View? = null
    private var dashboardContainer: FrameLayout? = null
    private var activeDisplay: DisplayController? = null
    private var devToolsRegistration: AutoCloseable? = null

    val isDashboardReady: Boolean get() = host.isReady

    fun attach(root: FrameLayout, gameSurface: View?, model: MainViewModel, splash: SplashScreen) {
        this.model = model
        this.gameSurface = gameSurface
        bars.enableTransparentEdgeToEdge()
        dashboard.start(model = model, splash = splash, onRequestOpenDisplay = ::openDisplay)
        activity.lifecycle.addObserver(this)

        val fill = FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        )
        // Layer 1 (above GameActivity's mSurfaceView): permanently mounted WebView host so Display
        // enter/exit never detaches or reloads Dashboard, and View.INVISIBLE lets unconsumed
        // ComposeView touches fall straight through to mSurfaceView -> Rust InputEngine.
        val webContainer = FrameLayout(activity).apply {
            layoutParams = FrameLayout.LayoutParams(fill)
        }
        dashboardContainer = webContainer
        host.attachContainer(webContainer)
        root.addView(webContainer)

        // Layer 2 (top): transparent Compose overlay for Launch/Restore, Display HUD, and transitions.
        val compose = ComposeView(activity).apply {
            layoutParams = FrameLayout.LayoutParams(fill)
            setContent { Content(model, webContainer) }
        }
        root.addView(compose)
        setSurfaceActive(model.display.value != null)
        devToolsRegistration?.close()
        devToolsRegistration = DevToolsExtensions.register(
            context = activity,
            point = DisplayExtension.POINT,
            impl = displayExtension,
            scope = activity.lifecycleScope,
        )
    }

    override fun onDestroy(owner: LifecycleOwner) {
        devToolsRegistration?.close()
        devToolsRegistration = null
        transitions.dispose()
        host.setPaused(false)
        dashboardContainer?.let(host::detachContainer)
        dashboardContainer = null
        gameSurface = null
        activeDisplay = null
    }

    private val displayExtension = object : DisplayExtension {
        override suspend fun open(containerId: String, containerName: String) {
            val id = containerId.trim()
            require(id.isNotEmpty()) { "display open 缺少 container_id" }
            val vm = checkNotNull(model) { "MainStage 尚未初始化 ViewModel" }
            val surface = host.surfaceState.value
            transitions.dispose()
            setSurfaceActive(true)
            vm.openDisplay(id, containerName.trim(), surface.dark, surface.oled)
        }

        override suspend fun close() {
            val vm = checkNotNull(model) { "MainStage 尚未初始化 ViewModel" }
            transitions.dispose()
            if (vm.display.value != null) {
                activeDisplay?.prepareExit()
                vm.closeDisplay()
                setSurfaceActive(false)
                bars.applyDashboardBars(host.surfaceState.value.dark)
            }
        }
    }

    fun onTopResumedChanged(isTopResumedActivity: Boolean) {
        snapshot.onTopResumedChanged(isTopResumedActivity)
    }

    fun onConfigurationChanged(newConfig: Configuration) {
        host.onConfigurationChanged(newConfig)
        if (model?.display?.value == null && !transitions.isBusy) {
            dashboard.syncSystemBars()
        }
    }

    fun onWindowFocusChanged(hasFocus: Boolean) {
        activeDisplay?.onWindowFocusChanged(hasFocus)
        if (hasFocus && model?.display?.value == null && !transitions.isBusy) {
            dashboard.syncSystemBars()
        }
    }

    fun onSurfaceAvailable(surface: Surface, width: Int, height: Int) {
        if (width > 0 && height > 0) {
            surfaceFlow.value = DisplayController.SurfaceSlot(surface, width, height)
        }
    }

    fun onSurfaceDestroyed() {
        activeDisplay?.onSurfaceDestroyed()
        surfaceFlow.value = null
    }

    @Composable
    private fun Content(model: MainViewModel, webContainer: FrameLayout) {
        val active by model.display.collectAsStateWithLifecycle()
        val surface by host.surfaceState.collectAsStateWithLifecycle()
        val showingDisplay = active != null && !dashboard.launching

        LaunchedEffect(showingDisplay, transitions.isExiting, surface.dark, surface.oled) {
            val pageColor = RosettaTheme.tokensFor(surface.dark, surface.oled).page.toArgb()
            webContainer.setBackgroundColor(pageColor)
            if (!transitions.isExiting) {
                webContainer.visibility = if (showingDisplay) View.INVISIBLE else View.VISIBLE
            }
        }

        val pauseWeb = showingDisplay && !transitions.isExiting && !transitions.isCoveringEnter
        LaunchedEffect(pauseWeb) {
            host.setPaused(pauseWeb)
        }

        Box(Modifier.fillMaxSize()) {
            dashboard.Content(covered = showingDisplay)
            if (showingDisplay) {
                active?.let { target ->
                    DisplayScreen.Route(
                        activity = activity,
                        bars = bars,
                        surfaceFlow = surfaceFlow,
                        target = target,
                        model = model,
                        suppressHud = transitions.isExiting,
                        transitionCovering = transitions.isCoveringEnter,
                        onReadyToReveal = ::revealDisplay,
                        onRequestExit = ::exitDisplay,
                        onController = { activeDisplay = it },
                    )
                }
            }
            transitions.Content()
        }
    }

    private fun openDisplay(
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        val vm = model ?: return
        if (vm.display.value != null) return
        transitions.enter(dark = dark, oled = oled) {
            setSurfaceActive(true)
            vm.openDisplay(containerId, containerName, dark, oled)
        }
    }

    private fun revealDisplay() {
        transitions.revealDisplay(onMidTransition = { activeDisplay?.applyImmersiveBars() })
    }

    private fun exitDisplay() {
        val vm = model ?: return
        val webContainer = dashboardContainer ?: return
        if (vm.display.value == null) return
        transitions.exit(
            dashboardContainer = webContainer,
            onPrepareExit = {
                activeDisplay?.prepareExit()
            },
            onCommitClose = {
                vm.closeDisplay()
                setSurfaceActive(false)
            },
        )
    }

    private fun setSurfaceActive(active: Boolean) {
        val surface = gameSurface ?: return
        surface.visibility = if (active) View.VISIBLE else View.INVISIBLE
        surface.isFocusable = active
        surface.isFocusableInTouchMode = active
        if (active) {
            surface.requestFocus()
        } else {
            surface.clearFocus()
        }
    }
}

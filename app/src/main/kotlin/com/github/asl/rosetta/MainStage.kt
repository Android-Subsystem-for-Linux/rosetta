package com.github.asl.rosetta

import android.content.res.Configuration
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
import com.github.asl.devtools.DevToolsExtensions
import com.github.asl.devtools.DisplayExtension
import com.github.asl.rosetta.dashboard.DashboardHost
import com.github.asl.rosetta.dashboard.DashboardScreen
import com.github.asl.rosetta.dashboard.launch.DashboardSnapshot
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.sys.core.FeatureNotInstalledException
import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject

/**
 * Activity-scoped root coordinator owning the persistent WebView `FrameLayout`, transparent
 * Compose overlay, lifecycle cleanup, and optional delegation to [DisplayStageExtension] when
 * the `display` feature split is installed.
 */
@ActivityScoped
class MainStage @Inject constructor(
    private val activity: ComponentActivity,
    private val host: DashboardHost,
    private val dashboard: DashboardScreen,
    private val snapshot: DashboardSnapshot,
    private val bars: WindowSystemBars,
) : DefaultLifecycleObserver {
    private var model: MainViewModel? = null
    private var displayExtension: DisplayStageExtension? = null
    private var dashboardContainer: FrameLayout? = null
    private var devToolsRegistration: AutoCloseable? = null

    val isDashboardReady: Boolean get() = host.isReady

    fun attach(
        root: FrameLayout,
        model: MainViewModel,
        splash: SplashScreen,
        displayExtension: DisplayStageExtension? = null,
    ) {
        this.model = model
        this.displayExtension = displayExtension
        bars.enableTransparentEdgeToEdge()
        dashboard.start(model = model, splash = splash, onRequestOpenDisplay = ::openDisplay)
        activity.lifecycle.addObserver(this)

        val fill = FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        )
        // Layer 1 (above any native display surface): permanently mounted WebView host so Display
        // enter/exit never detaches or reloads Dashboard, and View.INVISIBLE lets unconsumed
        // ComposeView touches fall straight through to the native display input engine.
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
        displayExtension?.syncSurfaceActive(model.display.value != null)
        devToolsRegistration?.close()
        devToolsRegistration = DevToolsExtensions.register(
            context = activity,
            point = DisplayExtension.POINT,
            impl = devToolsDisplayExtension,
            scope = activity.lifecycleScope,
        )
    }

    override fun onDestroy(owner: LifecycleOwner) {
        devToolsRegistration?.close()
        devToolsRegistration = null
        displayExtension?.dispose()
        displayExtension = null
        host.setPaused(false)
        dashboardContainer?.let(host::detachContainer)
        dashboardContainer = null
    }

    private val devToolsDisplayExtension = object : DisplayExtension {
        override suspend fun open(containerId: String, containerName: String) {
            val id = containerId.trim()
            require(id.isNotEmpty()) { "display open 缺少 container_id" }
            val ext = displayExtension ?: throw FeatureNotInstalledException(
                featureId = "display",
                annotation = "dev.asl.display",
            )
            val vm = checkNotNull(model) { "MainStage 尚未初始化 ViewModel" }
            val surface = host.surfaceState.value
            ext.openImmediate(vm, id, containerName.trim(), surface.dark, surface.oled)
        }

        override suspend fun close() {
            val vm = checkNotNull(model) { "MainStage 尚未初始化 ViewModel" }
            displayExtension?.closeImmediate(vm, host.surfaceState.value.dark)
        }
    }

    fun onTopResumedChanged(isTopResumedActivity: Boolean) {
        snapshot.onTopResumedChanged(isTopResumedActivity)
    }

    fun onConfigurationChanged(newConfig: Configuration) {
        host.onConfigurationChanged(newConfig)
        if (model?.display?.value == null && displayExtension?.isTransitionBusy != true) {
            dashboard.syncSystemBars()
        }
    }

    fun onWindowFocusChanged(hasFocus: Boolean) {
        if (hasFocus &&
            model?.display?.value == null &&
            displayExtension?.isTransitionBusy != true
        ) {
            dashboard.syncSystemBars()
        }
    }

    @Composable
    private fun Content(model: MainViewModel, webContainer: FrameLayout) {
        val active by model.display.collectAsStateWithLifecycle()
        val surface by host.surfaceState.collectAsStateWithLifecycle()
        val ext = displayExtension
        val showingDisplay = ext != null && active != null && !dashboard.launching
        val isExiting = ext?.isExiting == true
        val isCoveringEnter = ext?.isCoveringEnter == true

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

    private fun openDisplay(
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        val ext = displayExtension ?: throw FeatureNotInstalledException(
            featureId = "display",
            annotation = "dev.asl.display",
        )
        val vm = model ?: return
        ext.open(vm, containerId, containerName, dark, oled)
    }
}

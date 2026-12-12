package com.github.rosetta.app.dashboard

import android.content.res.Configuration
import android.util.Log
import android.view.accessibility.AccessibilityManager
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.ReportDrawnWhen
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.splashscreen.SplashScreen
import androidx.core.view.WindowCompat
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.app.MainViewModel
import com.github.rosetta.app.R
import com.github.rosetta.app.dashboard.launch.DashboardLaunchScreen
import com.github.rosetta.app.dashboard.launch.DashboardRestoreScreen
import com.github.rosetta.app.dashboard.launch.DashboardSnapshot
import com.github.rosetta.app.ui.theme.RosettaTheme
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.launch

/** Owns the Activity's native overlays. The process-scoped host keeps the WebView and its history. */
internal class DashboardScreen(
    private val activity: ComponentActivity,
    private val host: DashboardHost,
    private val model: MainViewModel,
    private val prompts: DashboardPrompts,
    private val snapshot: DashboardSnapshot,
    splash: SplashScreen,
) {
    private val bars = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
    private val progress = model.launchState
    private var launchScreen by mutableStateOf<DashboardLaunchScreen?>(null)
    private var restoreScreen by mutableStateOf<DashboardRestoreScreen?>(null)
    private var lateFailure: Exception? = null

    val launching: Boolean get() = launchScreen != null

    init {
        if (host.isReady) {
            updateBars(host.pageDark)
            splash.setOnExitAnimationListener { it.remove() }
        } else {
            updateBars(dark = false)
            val opening = openLaunchScreen(fromSplash = true)
            splash.setOnExitAnimationListener(opening::takeSystemSplash)
            startBootstrap(retry = false)
        }
    }

    @Composable
    fun Content() {
        val interactive = !launching && restoreScreen == null
        ReportDrawnWhen { !launching }
        BackHandler(enabled = interactive && host.canGoBack, onBack = host::goBack)
        DashboardViewport.Observe(activity, host, launchScreen, restoreScreen)
        BindDashboard(interactive)
        val dark = if (launching) isSystemInDarkTheme() else host.pageDark
        RosettaTheme(dark = dark, oled = !launching && host.pageOled) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(RosettaTheme.tokens.page)
                    .semantics { testTagsAsResourceId = true },
            ) {
                AndroidView(
                    factory = { FrameLayout(it).also(host::attachContainer) },
                    update = { host.setInteractive(interactive) },
                    onRelease = host::detachContainer,
                    modifier = Modifier.fillMaxSize(),
                )
                launchScreen?.Content()
                restoreScreen?.Content()
            }
        }
        if (interactive) {
            DashboardNotificationDialog.Offer(
                activity,
                model,
                host.pageDark,
                host.pageOled,
            )
        }
    }

    @Composable
    private fun BindDashboard(interactive: Boolean) {
        DisposableEffect(host) {
            host.attachUi(
                DashboardHost.UiHost(
                    activity = activity,
                    prompts = prompts,
                    onPageFailed = ::onPageFailed,
                    onRestoring = ::cover,
                    onPainted = { restoreScreen?.reveal(::uncover) },
                    onOpenDisplay = model::openDisplay,
                ),
            )
            onDispose {
                host.setInteractive(false)
                host.detachUi(activity)
                launchScreen?.dispose()
                launchScreen = null
                restoreScreen?.dispose()
                restoreScreen = null
            }
        }
        if (interactive) {
            DisposableEffect(snapshot) {
                snapshot.attach(activity, host)
                onDispose { snapshot.detach(activity) }
            }
        }
        LaunchedEffect(launching, host.pageDark) {
            if (!launching) updateBars(host.pageDark)
        }
        launchScreen?.let { screen ->
            LaunchedEffect(screen) { progress.stageLabel.collect(screen::stage) }
            LaunchedEffect(screen) {
                progress.importProgress.collect { share -> share?.let(screen::progress) }
            }
        }
    }

    private fun updateBars(dark: Boolean) {
        bars.isAppearanceLightStatusBars = !dark
        bars.isAppearanceLightNavigationBars = !dark
    }

    private fun openLaunchScreen(fromSplash: Boolean): DashboardLaunchScreen {
        launchScreen?.dispose()
        val night = activity.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        return DashboardLaunchScreen(
            context = activity,
            scope = activity.lifecycleScope,
            fromSplash = fromSplash,
            onSurface = { updateBars(night == Configuration.UI_MODE_NIGHT_YES) },
            onRetry = { startBootstrap(retry = true) },
        ).also { launchScreen = it }
    }

    private fun cover() {
        if (launching || restoreScreen != null) return
        restoreScreen = DashboardRestoreScreen(
            activity,
            activity.lifecycleScope,
            snapshot.consume(),
            checkNotNull(host.page),
        )
    }

    private fun uncover() {
        restoreScreen?.dispose()
        restoreScreen = null
    }

    private fun startBootstrap(retry: Boolean) {
        val opening = checkNotNull(launchScreen)
        lateFailure = null
        if (retry) host.retry()
        opening.begin(progress.stageLabel.value)
        progress.importProgress.value?.let(opening::progress)
        activity.lifecycleScope.launch {
            try {
                val frame = host.awaitFirstFrame(activity.lifecycle)
                opening.handOff(frame, { updateBars(frame.dark) }) {
                    handedOver(opening, frame)
                }
            } catch (error: Exception) {
                if (error is CancellationException && error !is TimeoutCancellationException) {
                    throw error
                }
                Log.e("DashboardScreen", "Dashboard launch failed", error)
                opening.failed(error)
            }
        }
    }

    private fun handedOver(opening: DashboardLaunchScreen, frame: DashboardBridge.Frame) {
        opening.dispose()
        launchScreen = null
        host.markHandedOver(frame)
        if (frame.containers &&
            activity.getSystemService(AccessibilityManager::class.java).isTouchExplorationEnabled
        ) {
            host.focusForAccessibility()
            host.focusTitle()
        }
        lateFailure?.let(::onPageFailed)
    }

    private fun onPageFailed(error: Exception) {
        if (launching) {
            lateFailure = error
            return
        }
        lateFailure = null
        val screen = openLaunchScreen(fromSplash = false)
        screen.begin(R.string.status_opening_page)
        screen.failed(error)
        restoreScreen?.dismiss(::uncover)
    }
}

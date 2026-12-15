package com.github.rosetta.app.dashboard

import android.content.res.Configuration
import android.util.Log
import android.view.accessibility.AccessibilityManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.ReportDrawnWhen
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
import androidx.core.splashscreen.SplashScreen
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.app.MainViewModel
import com.github.rosetta.app.R
import com.github.rosetta.app.dashboard.launch.DashboardLaunchScreen
import com.github.rosetta.app.dashboard.launch.DashboardRestoreScreen
import com.github.rosetta.app.dashboard.launch.DashboardSnapshot
import com.github.rosetta.app.ui.WindowSystemBars
import com.github.rosetta.app.ui.theme.RosettaTheme
import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.launch

/**
 * Owns the Activity's native Dashboard overlays (launch/restore/dialog) and bar synchronization.
 * The WebView itself lives in a sibling native `FrameLayout` owned by `MainStage` so Compose
 * never wraps it in `AndroidView`'s touch-intercepting `pointerInteropFilter`.
 */
@ActivityScoped
class DashboardScreen @Inject constructor(
    private val activity: ComponentActivity,
    private val host: DashboardHost,
    private val prompts: DashboardPrompts,
    private val snapshot: DashboardSnapshot,
    private val bars: WindowSystemBars,
) {
    private lateinit var model: MainViewModel
    private lateinit var onRequestOpenDisplay: (
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) -> Unit
    private var launchScreen by mutableStateOf<DashboardLaunchScreen?>(null)
    private var restoreScreen by mutableStateOf<DashboardRestoreScreen?>(null)
    private var lateFailure: Exception? = null

    val launching: Boolean get() = launchScreen != null

    fun start(
        model: MainViewModel,
        splash: SplashScreen,
        onRequestOpenDisplay: (
            containerId: String,
            containerName: String,
            dark: Boolean,
            oled: Boolean,
        ) -> Unit,
    ) {
        this.model = model
        this.onRequestOpenDisplay = onRequestOpenDisplay
        if (host.isReady) {
            bars.syncAppearance(host.pageDark)
            splash.setOnExitAnimationListener { it.remove() }
        } else {
            bars.syncAppearance(dark = false)
            val opening = openLaunchScreen(fromSplash = true)
            splash.setOnExitAnimationListener(opening::takeSystemSplash)
            startBootstrap(retry = false)
        }
    }

    fun syncSystemBars() {
        if (!launching) bars.syncAppearance(host.pageDark)
    }

    @Composable
    fun Content(covered: Boolean = false) {
        val interactive = !covered && !launching && restoreScreen == null
        ReportDrawnWhen { !launching }
        BackHandler(
            enabled = interactive && (host.hasOverlay || host.canGoBack),
            onBack = host::handleBack,
        )
        if (!covered) {
            DashboardViewport.Observe(activity, host, launchScreen, restoreScreen)
        }
        BindDashboard(interactive, covered)
        LaunchedEffect(interactive) { host.setInteractive(interactive) }
        val dark = if (launching) isSystemInDarkTheme() else host.pageDark
        if (!covered && (launchScreen != null || restoreScreen != null)) {
            RosettaTheme(dark = dark, oled = !launching && host.pageOled) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .semantics { testTagsAsResourceId = true },
                ) {
                    launchScreen?.Content()
                    restoreScreen?.Content()
                }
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
    private fun BindDashboard(interactive: Boolean, covered: Boolean) {
        DisposableEffect(host) {
            host.attachUi(
                DashboardHost.UiHost(
                    activity = activity,
                    prompts = prompts,
                    onPageFailed = ::onPageFailed,
                    onRestoring = ::cover,
                    onPainted = { restoreScreen?.reveal(::uncover) },
                    onOpenDisplay = onRequestOpenDisplay,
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
        LaunchedEffect(launching, host.pageDark, covered) {
            if (!launching && !covered) bars.syncAppearance(host.pageDark)
        }
        launchScreen?.let { screen ->
            LaunchedEffect(screen) { model.launchState.stageLabel.collect(screen::stage) }
            LaunchedEffect(screen) {
                model.launchState.importProgress.collect { share -> share?.let(screen::progress) }
            }
        }
    }

    private fun openLaunchScreen(fromSplash: Boolean): DashboardLaunchScreen {
        launchScreen?.dispose()
        return DashboardLaunchScreen(
            context = activity,
            scope = activity.lifecycleScope,
            fromSplash = fromSplash,
            onSurface = {
                val night = activity.resources.configuration.uiMode and
                    Configuration.UI_MODE_NIGHT_MASK
                bars.syncAppearance(night == Configuration.UI_MODE_NIGHT_YES)
            },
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
        opening.begin(model.launchState.stageLabel.value)
        model.launchState.importProgress.value?.let(opening::progress)
        activity.lifecycleScope.launch {
            try {
                val frame = host.awaitFirstFrame(activity.lifecycle)
                opening.handOff(frame, { bars.syncAppearance(frame.dark) }) {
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

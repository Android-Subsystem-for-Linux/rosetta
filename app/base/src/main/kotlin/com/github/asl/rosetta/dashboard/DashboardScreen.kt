package com.github.asl.rosetta.dashboard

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
import androidx.fragment.app.Fragment
import androidx.fragment.app.viewModels
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.R
import com.github.asl.rosetta.dashboard.launch.DashboardLaunchScreen
import com.github.asl.rosetta.dashboard.launch.DashboardRestoreScreen
import com.github.asl.rosetta.dashboard.launch.DashboardSnapshot
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.rosetta.ui.theme.RosettaTheme
import dagger.hilt.android.scopes.FragmentScoped
import javax.inject.Inject
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.launch

/**
 * Owns the Fragment's native Dashboard overlays (launch/restore/dialog) and bar synchronization.
 * The WebView itself lives in a sibling native `FrameLayout` owned by `MainFragment` so Compose
 * never wraps it in `AndroidView`'s touch-intercepting `pointerInteropFilter`.
 */
@FragmentScoped
class DashboardScreen @Inject constructor(
    private val fragment: Fragment,
    private val host: DashboardHost,
    private val prompts: DashboardPrompts,
    private val snapshot: DashboardSnapshot,
    private val bars: WindowSystemBars,
    private val splash: SplashScreen,
) {
    private val model: MainViewModel by fragment.viewModels()
    private val activity: ComponentActivity get() = fragment.requireActivity()
    private val viewLifecycleOwner: LifecycleOwner get() = fragment.viewLifecycleOwner

    private lateinit var onRequestOpenDisplay: (
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) -> Unit
    private var launchScreen by mutableStateOf<DashboardLaunchScreen?>(null)
    private var restoreScreen by mutableStateOf<DashboardRestoreScreen?>(null)
    private var pendingAccessibilityFocus by mutableStateOf(false)
    private var bootstrapJob: Job? = null

    val launching: Boolean get() = launchScreen != null

    fun start(
        onRequestOpenDisplay: (
            containerId: String,
            containerName: String,
            dark: Boolean,
            oled: Boolean,
        ) -> Unit,
    ) {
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
        val surface by host.surfaceState.collectAsStateWithLifecycle()
        val interactive = !covered && !launching && restoreScreen == null
        ReportDrawnWhen { !launching }
        BackHandler(
            enabled = interactive && (host.hasOverlay || host.canGoBack),
            onBack = host::handleBack,
        )
        if (!covered) {
            DashboardViewport.Observe(activity, host, launchScreen, restoreScreen)
        }
        BindDashboard(interactive, covered, surface.dark)
        LaunchedEffect(interactive, pendingAccessibilityFocus) {
            host.setInteractive(interactive)
            if (interactive && pendingAccessibilityFocus) {
                pendingAccessibilityFocus = false
                host.focusForAccessibility()
                host.focusTitle()
            }
        }
        val dark = if (launching) isSystemInDarkTheme() else surface.dark
        if (!covered && (launchScreen != null || restoreScreen != null)) {
            RosettaTheme(dark = dark, oled = !launching && surface.oled) {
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
        DashboardPermissionsDialog.Host(
            fragment = fragment,
            model = model,
            interactive = interactive,
            dark = surface.dark,
            oled = surface.oled,
        )
    }

    @Composable
    private fun BindDashboard(interactive: Boolean, covered: Boolean, pageDark: Boolean) {
        val pageFailure by host.pageFailure.collectAsStateWithLifecycle()
        DisposableEffect(host) {
            val hostActivity = activity
            host.attachUi(
                DashboardHost.UiHost(
                    activity = hostActivity,
                    prompts = prompts,
                    onRestoring = ::cover,
                    onPainted = { restoreScreen?.reveal(::uncover) },
                    onOpenDisplay = onRequestOpenDisplay,
                    onOpenPermissions = model::openPermissionsDialog,
                ),
            )
            onDispose {
                bootstrapJob?.cancel()
                bootstrapJob = null
                pendingAccessibilityFocus = false
                host.setInteractive(false)
                host.detachUi(hostActivity)
                launchScreen?.dispose()
                launchScreen = null
                restoreScreen?.dispose()
                restoreScreen = null
            }
        }
        if (interactive) {
            DisposableEffect(snapshot) {
                val owner = viewLifecycleOwner
                snapshot.attach(owner, host)
                onDispose { snapshot.detach(owner) }
            }
        }
        LaunchedEffect(launching, pageDark, covered) {
            if (!launching && !covered) bars.syncAppearance(pageDark)
        }
        LaunchedEffect(launching, pageFailure) {
            if (!launching && pageFailure != null) {
                host.consumePageFailure()?.let(::showPageFailure)
            }
        }
        launchScreen?.let { screen ->
            LaunchedEffect(screen) { model.launchState.stageLabel.collect(screen::stage) }
        }
    }

    private fun openLaunchScreen(fromSplash: Boolean): DashboardLaunchScreen {
        launchScreen?.dispose()
        return DashboardLaunchScreen(
            context = activity,
            scope = viewLifecycleOwner.lifecycleScope,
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
            viewLifecycleOwner.lifecycleScope,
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
        pendingAccessibilityFocus = false
        bootstrapJob?.cancel()
        if (retry) host.retry()
        opening.begin(model.launchState.stageLabel.value)
        val owner = viewLifecycleOwner
        bootstrapJob = owner.lifecycleScope.launch {
            try {
                val frame = host.awaitFirstFrame(owner.lifecycle)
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
        val failure = host.consumePageFailure()
        if (failure != null) {
            showPageFailure(failure)
            return
        }
        host.markHandedOver(frame)
        if (frame.containers &&
            activity.getSystemService(AccessibilityManager::class.java).isTouchExplorationEnabled
        ) {
            pendingAccessibilityFocus = true
        }
    }

    private fun showPageFailure(error: Exception) {
        val screen = openLaunchScreen(fromSplash = false)
        screen.begin(R.string.status_opening_page)
        screen.failed(error)
        restoreScreen?.dismiss(::uncover)
    }
}

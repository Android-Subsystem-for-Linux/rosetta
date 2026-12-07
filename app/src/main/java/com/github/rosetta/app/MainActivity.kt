package com.github.rosetta.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.accessibility.AccessibilityManager
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.systemBars
import androidx.compose.foundation.layout.union
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.graphics.Insets
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.core.view.WindowCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.lifecycle.withResumed
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowLayoutInfo
import com.github.rosetta.worker.QueuedWork
import com.github.rosetta.worker.SupervisorService
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Hosts the bundled Arcane web dashboard inside a full-screen Compose-embedded WebView. */
@AndroidEntryPoint
class MainActivity : ComponentActivity() {
    /** Holds an in-flight background snapshot until consumed by restore or discarded on resume. */
    private class PendingSnapshot {
        private var bitmap: Bitmap? = null
        private var closed = false

        @Synchronized
        fun complete(result: Bitmap?) {
            if (closed) {
                result?.recycle()
            } else {
                bitmap = result
            }
        }

        @Synchronized
        fun consume(): Bitmap? {
            closed = true
            val result = bitmap
            bitmap = null
            return result
        }

        @Synchronized
        fun discard() {
            closed = true
            bitmap?.recycle()
            bitmap = null
        }
    }

    @Inject lateinit var host: DashboardHost

    @Inject lateinit var appPreferences: AppPreferences

    @Inject lateinit var launchState: DashboardLaunchState

    private val prompts = DashboardPrompts(this)

    private var launchScreen by mutableStateOf<DashboardLaunchScreen?>(null)
    private var restoreScreen by mutableStateOf<DashboardRestoreScreen?>(null)
    private var showNotificationDialog by mutableStateOf(false)
    private var pageDark by mutableStateOf(false)
    private var pageOled by mutableStateOf(false)
    private lateinit var page: DashboardBridge.Frame
    private var snapshot: PendingSnapshot? = null
    private var lateFailure: Exception? = null
    private var canGoBack = false
    private var systemInsets = Insets.NONE
    private var separatingHinge: Rect? = null
    private var suppressRestoreCapture = false
    private var notificationOffer: Job? = null
    private var lastLightStatus: Boolean? = null
    private var lastLightNavigation: Boolean? = null
    private var reportedFullyDrawn = false

    private val notificationPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) {
                lifecycleScope.launch {
                    lifecycle.withResumed {
                        startForegroundService(
                            Intent(this@MainActivity, SupervisorService::class.java),
                        )
                    }
                }
            }
        }

    private val back = object : OnBackPressedCallback(false) {
        override fun handleOnBackPressed() = host.goBack()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        val transparent = SystemBarStyle.dark(Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = transparent, navigationBarStyle = transparent)
        updateBars(lightStatus = true, lightNavigation = true)

        val alreadyReady = host.isReady
        if (alreadyReady) {
            val livePage = checkNotNull(host.page)
            page = livePage
            pageDark = host.pageDark
            pageOled = host.pageOled
            canGoBack = host.canGoBack
            updateBars(!pageDark, !pageDark)
            splash.setOnExitAnimationListener { it.remove() }
            markFullyDrawn()
        } else {
            val opening = openLaunchScreen(fromSplash = true)
            splash.setOnExitAnimationListener(opening::takeSystemSplash)
        }

        host.attachUi(
            DashboardHost.UiHost(
                activity = this,
                prompts = prompts,
                onBackStack = ::onBackStack,
                onPageFailed = ::onPageFailed,
                onRestoring = { cover(consumeSnapshot()) },
                onPainted = { restoreScreen?.reveal(::uncover) },
                onScheme = ::onPageScheme,
                onOpenDisplay = ::openDisplay,
            ),
        )

        setContent { MainContent() }
        observeLaunchState()
        observeFoldableLayout()
        onBackPressedDispatcher.addCallback(this, back)
        updateBack()
        if (!alreadyReady) {
            startBootstrap(retry = false)
        }
    }

    /**
     * Captures the page as soon as the app loses top-resumed position so [PixelCopy] reads the
     * window before [onStop] tears down the hardware surface; consumed only if the renderer dies
     * in the background.
     */
    override fun onTopResumedActivityChanged(isTopResumedActivity: Boolean) {
        super.onTopResumedActivityChanged(isTopResumedActivity)
        if (isTopResumedActivity) discardSnapshot() else capturePage()
    }

    /** Fallback capture for pauses that do not lose top-resumed first, such as sleep. */
    override fun onPause() {
        super.onPause()
        capturePage()
    }

    override fun onResume() {
        super.onResume()
        suppressRestoreCapture = false
        discardSnapshot()
    }

    override fun onDestroy() {
        discardSnapshot()
        notificationOffer?.cancel()
        notificationOffer = null
        showNotificationDialog = false
        launchScreen?.dispose()
        launchScreen = null
        restoreScreen?.dispose()
        restoreScreen = null
        host.detachUi(this)
        super.onDestroy()
    }

    @Composable
    private fun MainContent() {
        SystemInsetsObserver()
        val pageInteractive = launchScreen == null && restoreScreen == null
        val activeDark = if (launchScreen == null) pageDark else isSystemInDarkTheme()
        val activeOled = if (launchScreen == null) pageOled else false
        RosettaTheme(dark = activeDark, oled = activeOled) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(RosettaTheme.tokens.page)
                    .semantics { testTagsAsResourceId = true },
            ) {
                AndroidView(
                    factory = { context ->
                        FrameLayout(context).also(host::attachContainer)
                    },
                    update = {
                        host.setInteractive(pageInteractive)
                    },
                    onRelease = host::detachContainer,
                    modifier = Modifier.fillMaxSize(),
                )
                // Launch screen sits below restore screen so a failed restore fades out over it.
                launchScreen?.Content()
                restoreScreen?.Content()
            }
        }
        if (showNotificationDialog && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            DashboardNotificationDialog.Content(
                dark = pageDark,
                oled = pageOled,
                onAllow = {
                    showNotificationDialog = false
                    notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
                },
                onSkip = { showNotificationDialog = false },
            )
        }
    }

    @Composable
    private fun SystemInsetsObserver() {
        val density = LocalDensity.current
        val layoutDirection = LocalLayoutDirection.current
        val bars = WindowInsets.systemBars.union(WindowInsets.displayCutout)
        val left = bars.getLeft(density, layoutDirection)
        val top = bars.getTop(density)
        val right = bars.getRight(density, layoutDirection)
        val bottom = bars.getBottom(density)
        LaunchedEffect(left, top, right, bottom) {
            updateSystemInsets(Insets.of(left, top, right, bottom))
        }
    }

    private fun observeLaunchState() {
        lifecycleScope.launch {
            launchState.stageLabel.collect { label -> launchScreen?.stage(label) }
        }
        lifecycleScope.launch {
            launchState.importProgress.collect { share ->
                if (share != null) launchScreen?.progress(share)
            }
        }
    }

    private fun updateSystemInsets(bars: Insets) {
        val density = resources.displayMetrics.density
        val insetCss = mapOf(
            "--rosetta-inset-top" to "${bars.top / density}px",
            "--rosetta-inset-bottom" to "${bars.bottom / density}px",
            "--rosetta-inset-left" to "${bars.left / density}px",
            "--rosetta-inset-right" to "${bars.right / density}px",
        )
        systemInsets = bars
        launchScreen?.setSafeArea(systemInsets, separatingHinge)
        restoreScreen?.setSafeArea(systemInsets)
        host.updateViewport(insets = insetCss)
    }

    private fun capturePage() {
        if (suppressRestoreCapture || snapshot != null || launchScreen != null ||
            restoreScreen != null
        ) {
            return
        }
        val radius = SNAPSHOT_BLUR_DP * resources.displayMetrics.density
        val appContext = applicationContext
        val pending = PendingSnapshot()
        snapshot = pending
        host.capturePixels(window, QueuedWork.handler) { raw ->
            if (raw == null) {
                pending.complete(null)
                return@capturePixels
            }
            try {
                val blurred = BitmapBlur.blur(appContext, raw, radius)
                if (blurred !== raw) raw.recycle()
                pending.complete(blurred)
            } catch (error: Exception) {
                raw.recycle()
                Log.w(TAG, "Could not blur captured page snapshot", error)
                pending.complete(null)
            }
        }
    }

    private fun consumeSnapshot(): Bitmap? {
        val pending = snapshot ?: return null
        snapshot = null
        return pending.consume()
    }

    private fun discardSnapshot() {
        val pending = snapshot ?: return
        snapshot = null
        pending.discard()
    }

    private fun openLaunchScreen(fromSplash: Boolean): DashboardLaunchScreen {
        launchScreen?.dispose()
        val night = isNightMode()
        val screen = DashboardLaunchScreen(
            context = this,
            scope = lifecycleScope,
            fromSplash = fromSplash,
            onSurface = { updateBars(!night, !night) },
            onRetry = { startBootstrap(retry = true) },
        )
        screen.setSafeArea(systemInsets, separatingHinge)
        launchScreen = screen
        updateBack()
        return screen
    }

    /** Covers the handed-over page while its WebView renderer restores; [picture] is blurred. */
    private fun cover(picture: Bitmap?) {
        if (launchScreen != null || restoreScreen != null) return
        host.setInteractive(false)
        notificationOffer?.cancel()
        notificationOffer = null
        val screen = DashboardRestoreScreen(this, lifecycleScope, picture, page)
        screen.setSafeArea(systemInsets)
        restoreScreen = screen
        updateBack()
    }

    private fun uncover() {
        restoreScreen?.dispose()
        restoreScreen = null
        updateBack()
        offerNotificationPermission()
    }

    /**
     * Joins the process-scoped dashboard bootstrap (or retries after a failure) and hands the
     * screen over once the first page paints.
     */
    private fun startBootstrap(retry: Boolean) {
        val opening = checkNotNull(launchScreen)
        lateFailure = null
        if (retry) host.retry()
        opening.begin(launchState.stageLabel.value)
        launchState.importProgress.value?.let(opening::progress)
        lifecycleScope.launch {
            try {
                val frame = host.awaitFirstFrame(lifecycle)
                opening.handOff(frame, { updateBars(!frame.dark, !frame.dark) }) {
                    handedOver(opening, frame)
                }
            } catch (error: Exception) {
                if (error is CancellationException && error !is TimeoutCancellationException) {
                    throw error
                }
                Log.e(TAG, "Dashboard launch failed", error)
                opening.failed(error)
            }
        }
    }

    private fun handedOver(opening: DashboardLaunchScreen, frame: DashboardBridge.Frame) {
        if (launchScreen === opening) {
            opening.dispose()
            launchScreen = null
        }
        page = frame
        pageDark = frame.dark
        pageOled = frame.oled
        host.markHandedOver(frame)
        markFullyDrawn()
        updateBack()
        if (frame.containers &&
            getSystemService(AccessibilityManager::class.java).isTouchExplorationEnabled
        ) {
            host.focusForAccessibility()
            host.focusTitle()
        }
        val failure = lateFailure
        if (failure != null) showPageFailure(failure) else offerNotificationPermission()
    }

    private fun offerNotificationPermission() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        if (showNotificationDialog || launchScreen != null || restoreScreen != null) return
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        notificationOffer?.cancel()
        notificationOffer = lifecycleScope.launch {
            if (appPreferences.isNotificationPromptShown()) {
                notificationOffer = null
                return@launch
            }
            lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                delay(NOTIFICATION_PROMPT_DELAY)
                if (launchScreen != null || restoreScreen != null || showNotificationDialog) {
                    return@repeatOnLifecycle
                }
                if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
                    PackageManager.PERMISSION_GRANTED &&
                    !appPreferences.isNotificationPromptShown()
                ) {
                    appPreferences.markNotificationPromptShown()
                    showNotificationDialog = true
                }
                notificationOffer = null
                this@launch.cancel()
            }
        }
    }

    private fun onBackStack(value: Boolean) {
        canGoBack = value
        updateBack()
    }

    private fun updateBack() {
        back.isEnabled = canGoBack && launchScreen == null && restoreScreen == null
    }

    /** A page that fails after the hand-off gets the launch screen back, with the error shown. */
    private fun onPageFailed(error: Exception) {
        if (launchScreen != null) {
            lateFailure = error
            return
        }
        showPageFailure(error)
    }

    private fun showPageFailure(error: Exception) {
        lateFailure = null
        notificationOffer?.cancel()
        notificationOffer = null
        val screen = openLaunchScreen(fromSplash = false)
        screen.begin(R.string.status_opening_page)
        screen.failed(error)
        restoreScreen?.dismiss(::uncover)
    }

    private fun onPageScheme(dark: Boolean, oled: Boolean) {
        pageDark = dark
        pageOled = oled
        if (launchScreen == null) updateBars(!dark, !dark)
    }

    private fun openDisplay(
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        suppressRestoreCapture = true
        discardSnapshot()
        startActivity(DisplayActivity.createIntent(this, containerId, containerName, dark, oled))
    }

    private fun observeFoldableLayout() {
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                WindowInfoTracker.getOrCreate(this@MainActivity)
                    .windowLayoutInfo(this@MainActivity)
                    .collect(::updateFoldableCss)
            }
        }
    }

    private fun updateFoldableCss(info: WindowLayoutInfo) {
        val fold = info.displayFeatures.filterIsInstance<FoldingFeature>()
            .firstOrNull { it.isSeparating }
        val density = resources.displayMetrics.density
        val posture: String
        val hingeCss: Map<String, String>
        if (fold != null) {
            val bounds = fold.bounds
            posture = when (fold.orientation) {
                FoldingFeature.Orientation.VERTICAL -> "book"
                FoldingFeature.Orientation.HORIZONTAL -> "tabletop"
                else -> "flat"
            }
            hingeCss = mapOf(
                "--rosetta-hinge-left" to "${bounds.left / density}px",
                "--rosetta-hinge-width" to "${bounds.width() / density}px",
                "--rosetta-hinge-top" to "${bounds.top / density}px",
                "--rosetta-hinge-height" to "${bounds.height() / density}px",
            )
        } else {
            posture = "flat"
            hingeCss = mapOf(
                "--rosetta-hinge-left" to "50%",
                "--rosetta-hinge-width" to "0px",
                "--rosetta-hinge-top" to "0px",
                "--rosetta-hinge-height" to "0px",
            )
        }
        separatingHinge = fold?.bounds
        launchScreen?.setSafeArea(systemInsets, separatingHinge)
        restoreScreen?.setSafeArea(systemInsets)
        host.updateViewport(hinge = hingeCss, posture = posture)
    }

    private fun updateBars(lightStatus: Boolean, lightNavigation: Boolean) {
        if (lastLightStatus == lightStatus && lastLightNavigation == lightNavigation) return
        lastLightStatus = lightStatus
        lastLightNavigation = lightNavigation
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.isAppearanceLightStatusBars = lightStatus
        controller.isAppearanceLightNavigationBars = lightNavigation
    }

    private fun markFullyDrawn() {
        if (reportedFullyDrawn) return
        reportedFullyDrawn = true
        reportFullyDrawn()
    }

    private fun isNightMode(): Boolean =
        (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES

    private companion object {
        const val TAG = "MainActivity"
        const val SNAPSHOT_BLUR_DP = 8f
        val NOTIFICATION_PROMPT_DELAY = 3.seconds
    }
}

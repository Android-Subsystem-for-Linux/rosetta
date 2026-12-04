package com.github.rosetta.app

import android.Manifest
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.View
import android.view.accessibility.AccessibilityManager
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.RequiresApi
import androidx.compose.foundation.background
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
import androidx.core.content.edit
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
import com.github.rosetta.arch.QueuedWork
import com.github.rosetta.arch.SupervisorService
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONObject
import org.mozilla.geckoview.GeckoResult
import org.mozilla.geckoview.GeckoView
import org.mozilla.geckoview.GeckoWebExecutor

/** Hosts the bundled Arcane web dashboard inside a full-screen Compose-embedded GeckoView. */
class MainActivity : ComponentActivity() {
    private lateinit var browser: DashboardBrowser
    private var launchScreen by mutableStateOf<DashboardLaunchScreen?>(null)
    private var restoreScreen by mutableStateOf<DashboardRestoreScreen?>(null)
    private var showNotificationDialog by mutableStateOf(false)
    private var pageDark by mutableStateOf(false)
    private lateinit var page: DashboardBridge.Frame
    private var snapshot: GeckoResult<Bitmap>? = null
    private var session: ArcaneBootstrap.Session? = null
    private var bridge: DashboardBridge? = null
    private var lateFailure: Exception? = null
    private var canGoBack = false
    private var insetCss: Map<String, String> = emptyMap()
    private var hingeCss: Map<String, String> = emptyMap()
    private var posture = "flat"
    private var systemInsets = Insets.NONE
    private var separatingHinge: Rect? = null
    private var suppressRestoreCapture = false
    private var notificationOffer: Job? = null
    private var lastLightStatus: Boolean? = null
    private var lastLightNavigation: Boolean? = null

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
        override fun handleOnBackPressed() = browser.goBack()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        val transparent = SystemBarStyle.dark(Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = transparent, navigationBarStyle = transparent)
        updateBars(lightStatus = true, lightNavigation = true)

        // The runtime starts loading Gecko here, in parallel with the splash and the engine.
        browser = DashboardBrowser(this, ::onBackStack, ::onPageFailed, { cover(null) }) {
            restoreScreen?.reveal(::uncover)
        }

        val opening = openLaunchScreen(fromSplash = true)
        setContent { MainContent() }
        splash.setOnExitAnimationListener(opening::takeSystemSplash)
        observeFoldableLayout()
        onBackPressedDispatcher.addCallback(this, back)
        startBootstrap()
    }

    /**
     * Captures the page as soon as the app loses the top resumed position: with shell transitions
     * [onPause] and [onStop] arrive milliseconds apart after the transition ends, so a readback
     * started in [onPause] is aborted when [onStop] destroys the surface and pauses the compositor.
     */
    @RequiresApi(Build.VERSION_CODES.Q)
    override fun onTopResumedActivityChanged(isTopResumedActivity: Boolean) {
        super.onTopResumedActivityChanged(isTopResumedActivity)
        if (isTopResumedActivity) snapshot = null else capturePage()
    }

    /** API 26–28 equivalent of [onTopResumedActivityChanged], covering Android 9 recents gestures. */
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) return
        if (hasFocus) snapshot = null else capturePage()
    }

    /** Fallback capture for pauses that do not lose top-resumed or window focus first, such as sleep. */
    override fun onPause() {
        super.onPause()
        capturePage()
    }

    override fun onStart() {
        super.onStart()
        val pending = snapshot ?: return
        snapshot = null
        pending.runCatching {
            poll(0)
        }.onSuccess {
            cover(it)
        }.onFailure {
            Log.w(TAG, "Could not capture the page as the app left", it)
        }
    }

    override fun onResume() {
        super.onResume()
        suppressRestoreCapture = false
        snapshot = null
    }

    override fun onDestroy() {
        notificationOffer?.cancel()
        notificationOffer = null
        showNotificationDialog = false
        launchScreen?.dispose()
        launchScreen = null
        restoreScreen?.dispose()
        restoreScreen = null
        session?.close()
        session = null
        browser.close()
        super.onDestroy()
    }

    @Composable
    private fun MainContent() {
        SystemInsetsObserver()
        val pageInteractive = launchScreen == null && restoreScreen == null
        RosettaTheme {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(RosettaTheme.tokens.page)
                    .semantics { testTagsAsResourceId = true },
            ) {
                AndroidView(
                    factory = { context ->
                        GeckoView(context).also { view ->
                            view.importantForAccessibility =
                                View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
                            view.isFocusable = false
                            browser.attachView(view)
                        }
                    },
                    update = { view ->
                        view.importantForAccessibility = if (pageInteractive) {
                            View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
                        } else {
                            View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
                        }
                        if (pageInteractive) {
                            view.isFocusableInTouchMode = true
                        } else {
                            view.isFocusable = false
                        }
                    },
                    onRelease = { view -> browser.detachView(view) },
                    modifier = Modifier.fillMaxSize(),
                )
                // Launch screen sits below restore screen so a failed restore fades out over it.
                launchScreen?.Content()
                restoreScreen?.Content()
            }
        }
        browser.prompts.Content(dark = pageDark)
        if (showNotificationDialog && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            DashboardNotificationDialog.Content(
                dark = pageDark,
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

    private fun updateSystemInsets(bars: Insets) {
        val density = resources.displayMetrics.density
        insetCss = mapOf(
            "--rosetta-inset-top" to "${bars.top / density}px",
            "--rosetta-inset-bottom" to "${bars.bottom / density}px",
            "--rosetta-inset-left" to "${bars.left / density}px",
            "--rosetta-inset-right" to "${bars.right / density}px",
        )
        systemInsets = bars
        viewportChanged()
    }

    private fun capturePage() {
        if (suppressRestoreCapture || snapshot != null || launchScreen != null ||
            restoreScreen != null
        ) {
            return
        }
        val appContext = applicationContext
        val radius = SNAPSHOT_BLUR_DP * resources.displayMetrics.density
        snapshot = browser.capturePixels()?.withHandler(QueuedWork.handler)?.map { picture ->
            picture?.let { BitmapBlur.blur(appContext, it, radius) }
        }
    }

    private fun openLaunchScreen(fromSplash: Boolean): DashboardLaunchScreen {
        launchScreen?.dispose()
        val night = isNightMode()
        val screen = DashboardLaunchScreen(
            context = this,
            scope = lifecycleScope,
            fromSplash = fromSplash,
            onSurface = { updateBars(!night, !night) },
            onRetry = ::startBootstrap,
        )
        screen.setSafeArea(systemInsets, separatingHinge)
        launchScreen = screen
        updateBack()
        return screen
    }

    /** Covers the handed-over page until it paints again; [picture] is how it looked. */
    private fun cover(picture: Bitmap?) {
        if (launchScreen != null || restoreScreen != null) return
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
     * Prepares the engine and the Gecko session in parallel, signs in, and opens the containers
     * page. A failure before sign-in drops the session, so retrying prepares the services again;
     * a page failure keeps it and only opens a new document.
     */
    private fun startBootstrap() {
        val opening = checkNotNull(launchScreen)
        lateFailure = null
        bridge = null
        val first = if (session == null) {
            R.string.status_starting_engine
        } else {
            R.string.status_opening_page
        }
        opening.begin(first)
        lifecycleScope.launch {
            try {
                val ready = coroutineScope {
                    val services = async(start = CoroutineStart.UNDISPATCHED) {
                        prepareServices(opening, browser.executor)
                    }
                    browser.prepare()
                    services.await()
                }
                opening.stage(R.string.status_opening_page)
                val page =
                    DashboardBridge(
                        scope = lifecycleScope,
                        session = ready,
                        viewportSize = browser::viewportSize,
                        viewport = ::viewportMessage,
                        onScheme = ::onPageScheme,
                        onOpenDisplay = ::openDisplay,
                    )
                bridge = page
                browser.load(ready.landingUrl, page)
                val frame = page.firstFrame(lifecycle)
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

    private suspend fun prepareServices(
        opening: DashboardLaunchScreen,
        executor: GeckoWebExecutor,
    ): ArcaneBootstrap.Session {
        val fresh = session == null
        val current = session ?: ArcaneBootstrap(this).ensureReady(
            { label -> runOnUiThread { opening.stage(label) } },
            { share -> runOnUiThread { opening.progress(share) } },
        ).also { session = it }
        if (fresh) opening.stage(R.string.status_signing_in)
        try {
            current.signIn(executor)
        } catch (error: Exception) {
            session = null
            current.close()
            throw error
        }
        return current
    }

    private fun handedOver(opening: DashboardLaunchScreen, frame: DashboardBridge.Frame) {
        if (launchScreen === opening) {
            opening.dispose()
            launchScreen = null
        }
        page = frame
        pageDark = frame.dark
        updateBack()
        if (frame.containers &&
            getSystemService(AccessibilityManager::class.java).isTouchExplorationEnabled
        ) {
            browser.focusForAccessibility()
            bridge?.focusTitle()
        }
        val failure = lateFailure
        if (failure != null) showPageFailure(failure) else offerNotificationPermission()
    }

    private fun offerNotificationPermission() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        if (showNotificationDialog || launchScreen != null || restoreScreen != null) return
        val preferences = getPreferences(MODE_PRIVATE)
        if (!shouldOfferNotificationPermission(preferences)) return
        notificationOffer?.cancel()
        notificationOffer = lifecycleScope.launch {
            lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                delay(NOTIFICATION_PROMPT_DELAY)
                if (launchScreen != null || restoreScreen != null || showNotificationDialog) {
                    return@repeatOnLifecycle
                }
                if (shouldOfferNotificationPermission(preferences)) {
                    preferences.edit {
                        putBoolean(NOTIFICATION_PROMPT_SHOWN, true)
                    }
                    showNotificationDialog = true
                }
                notificationOffer = null
                this@launch.cancel()
            }
        }
    }

    @RequiresApi(Build.VERSION_CODES.TIRAMISU)
    private fun shouldOfferNotificationPermission(preferences: SharedPreferences): Boolean =
        checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED &&
            !preferences.getBoolean(NOTIFICATION_PROMPT_SHOWN, false)

    private fun onBackStack(value: Boolean) {
        canGoBack = value
        updateBack()
    }

    private fun updateBack() {
        back.isEnabled = canGoBack && launchScreen == null && restoreScreen == null
    }

    /** A page that fails after the hand-off gets the launch screen back, with the error shown. */
    private fun onPageFailed(error: Exception) {
        Log.e(TAG, "Dashboard page failed", error)
        if (bridge?.fail(error) == true) return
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

    private fun onPageScheme(dark: Boolean) {
        pageDark = dark
        if (launchScreen == null) updateBars(!dark, !dark)
    }

    private fun openDisplay(
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        suppressRestoreCapture = true
        snapshot = null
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
        viewportChanged()
    }

    private fun viewportChanged() {
        launchScreen?.setSafeArea(systemInsets, separatingHinge)
        restoreScreen?.setSafeArea(systemInsets)
        bridge?.post(viewportMessage())
    }

    /** Safe-area and hinge CSS variables; Gecko's own env() insets omit the system bars below API 30. */
    private fun viewportMessage(): JSONObject = JSONObject()
        .put("type", "viewport")
        .put("properties", JSONObject(insetCss + hingeCss))
        .put("posture", posture)

    private fun updateBars(lightStatus: Boolean, lightNavigation: Boolean) {
        if (lastLightStatus == lightStatus && lastLightNavigation == lightNavigation) return
        lastLightStatus = lightStatus
        lastLightNavigation = lightNavigation
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.isAppearanceLightStatusBars = lightStatus
        controller.isAppearanceLightNavigationBars = lightNavigation
    }

    private fun isNightMode(): Boolean =
        (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES

    private companion object {
        const val TAG = "MainActivity"
        const val NOTIFICATION_PROMPT_SHOWN = "notification_prompt_shown"
        const val SNAPSHOT_BLUR_DP = 8f
        val NOTIFICATION_PROMPT_DELAY = 3.seconds
    }
}

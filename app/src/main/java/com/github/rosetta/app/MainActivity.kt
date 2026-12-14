package com.github.rosetta.app

import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Bundle
import android.view.PixelCopy
import android.view.SurfaceHolder
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.AndroidUiDispatcher
import androidx.compose.ui.platform.ComposeView
import androidx.core.graphics.Insets
import androidx.core.graphics.createBitmap
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.app.dashboard.DashboardHost
import com.github.rosetta.app.dashboard.DashboardPrompts
import com.github.rosetta.app.dashboard.DashboardScreen
import com.github.rosetta.app.dashboard.launch.DashboardSnapshot
import com.github.rosetta.app.display.DisplayController
import com.github.rosetta.app.display.DisplayScreen
import com.github.rosetta.app.display.DisplayTransitionOverlay
import com.github.rosetta.app.ui.theme.RosettaTheme
import com.github.rosetta.worker.QueuedWork
import com.google.androidgamesdk.GameActivity
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject
import kotlin.coroutines.resume
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull

@AndroidEntryPoint
class MainActivity : GameActivity() {
    @Inject lateinit var host: DashboardHost

    private val model by viewModels<MainViewModel>()
    private val prompts = DashboardPrompts(this)
    private val snapshot = DashboardSnapshot()
    private val surfaceFlow = MutableStateFlow<DisplayController.SurfaceSlot?>(null)
    private lateinit var dashboard: DashboardScreen
    private lateinit var dashboardContainer: FrameLayout

    private var remote: DisplayController? = null
    private var transitionOverlay by mutableStateOf<DisplayTransitionOverlay?>(null)
    private var transitioning = false

    override fun onSetUpWindow() {
        // Omit GameActivity's default window.setFormat(PixelFormat.RGB_565) so Dashboard WebView
        // and Compose gradients retain full 32-bit RGBA_8888 fidelity (soft input mode is already
        // declared in AndroidManifest.xml).
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        val transparent = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = transparent, navigationBarStyle = transparent)
        dashboard = DashboardScreen(
            activity = this,
            host = host,
            model = model,
            prompts = prompts,
            snapshot = snapshot,
            splash = splash,
            onRequestOpenDisplay = ::startEnterDisplay,
        )
        attachViewLayers()
        setSurfaceActive(model.display.value != null)
    }

    override fun onDestroy() {
        transitionOverlay?.dispose()
        transitionOverlay = null
        if (::dashboardContainer.isInitialized) {
            host.detachContainer(dashboardContainer)
        }
        super.onDestroy()
    }

    override fun onTopResumedActivityChanged(isTopResumedActivity: Boolean) {
        super.onTopResumedActivityChanged(isTopResumedActivity)
        snapshot.onTopResumedChanged(isTopResumedActivity)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        host.onConfigurationChanged(newConfig)
        if (model.display.value == null && !transitioning) {
            dashboard.syncSystemBars()
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        remote?.onWindowFocusChanged(hasFocus)
        if (hasFocus && model.display.value == null && !transitioning) {
            dashboard.syncSystemBars()
        }
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        super.surfaceCreated(holder)
        val frame = holder.surfaceFrame
        if (frame.width() > 0 && frame.height() > 0) {
            surfaceFlow.value =
                DisplayController.SurfaceSlot(holder.surface, frame.width(), frame.height())
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        super.surfaceChanged(holder, format, width, height)
        if (width > 0 && height > 0) {
            surfaceFlow.value = DisplayController.SurfaceSlot(holder.surface, width, height)
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        surfaceFlow.value = null
        super.surfaceDestroyed(holder)
    }

    private fun attachViewLayers() {
        val root = findViewById<FrameLayout>(contentViewId)
        val fill = FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        )
        // Layer 1 (above GameActivity's mSurfaceView): permanently mounted WebView host so Display
        // enter/exit never detaches or reloads Dashboard, and hiding it via View.INVISIBLE lets
        // unconsumed ComposeView touches fall straight through to mSurfaceView -> Rust InputEngine.
        dashboardContainer = FrameLayout(this).apply {
            layoutParams = FrameLayout.LayoutParams(fill)
        }
        host.attachContainer(dashboardContainer)
        root.addView(dashboardContainer)

        // Layer 2 (top): transparent Compose overlay hosting Launch/Restore, Display HUD, and transitions.
        val compose = ComposeView(this).apply {
            layoutParams = FrameLayout.LayoutParams(fill)
            setContent {
                val active by model.display.collectAsStateWithLifecycle()
                val showingDisplay = active != null && !dashboard.launching
                LaunchedEffect(showingDisplay, host.pageDark, host.pageOled) {
                    val pageColor = RosettaTheme.tokensFor(host.pageDark, host.pageOled).page
                    dashboardContainer.setBackgroundColor(pageColor.toArgb())
                    dashboardContainer.visibility =
                        if (showingDisplay) View.INVISIBLE else View.VISIBLE
                }
                Box(Modifier.fillMaxSize()) {
                    dashboard.Content(covered = showingDisplay)
                    if (showingDisplay) {
                        val target = active
                        if (target != null) {
                            DisplayScreen.Route(
                                activity = this@MainActivity,
                                surfaceFlow = surfaceFlow,
                                target = target,
                                model = model,
                                onReadyToReveal = ::onDisplayReadyToReveal,
                                onRequestExit = ::startExitDisplay,
                                onController = { remote = it },
                            )
                        }
                    }
                    transitionOverlay?.Content()
                }
            }
        }
        root.addView(compose)
    }

    private fun setSurfaceActive(active: Boolean) {
        val surface = mSurfaceView ?: return
        surface.visibility = if (active) View.VISIBLE else View.INVISIBLE
        surface.isFocusable = active
        surface.isFocusableInTouchMode = active
        if (active) {
            surface.requestFocus()
        } else {
            surface.clearFocus()
        }
    }

    private fun startEnterDisplay(
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        if (transitioning || model.display.value != null) return
        transitioning = true
        lifecycleScope.launch(AndroidUiDispatcher.Main) {
            val picture = captureDashboardPixels()
            val overlay = DisplayTransitionOverlay(
                context = this@MainActivity,
                scope = lifecycleScope,
                direction = DisplayTransitionOverlay.Direction.ENTER,
                picture = picture,
                dark = dark,
                oled = oled,
                insets = currentSystemInsets(),
            )
            transitionOverlay?.dispose()
            transitionOverlay = overlay
            // Let Compose paint the frozen Dashboard cover before swapping underneath.
            withFrameNanos { }
            hideImmersiveBars()
            setSurfaceActive(true)
            model.openDisplay(containerId, containerName, dark, oled)
        }
    }

    private fun onDisplayReadyToReveal() {
        val overlay = transitionOverlay
        if (overlay == null) {
            remote?.applyImmersiveBars()
            transitioning = false
            return
        }
        overlay.revealDisplay(
            onMidTransition = { remote?.applyImmersiveBars() },
            onFinished = {
                if (transitionOverlay === overlay) transitionOverlay = null
                transitioning = false
            },
        )
    }

    private fun startExitDisplay() {
        if (transitioning && transitionOverlay != null) {
            transitionOverlay?.dispose()
            transitionOverlay = null
        }
        transitioning = true
        val target = model.display.value
        remote?.prepareExit()
        lifecycleScope.launch(AndroidUiDispatcher.Main) {
            val picture = captureWindowPixels()
            val overlay = DisplayTransitionOverlay(
                context = this@MainActivity,
                scope = lifecycleScope,
                direction = DisplayTransitionOverlay.Direction.EXIT,
                picture = picture,
                dark = target?.dark ?: host.pageDark,
                oled = target?.oled ?: host.pageOled,
                insets = currentSystemInsets(),
            )
            transitionOverlay = overlay
            withFrameNanos { }
            model.closeDisplay()
            setSurfaceActive(false)
            overlay.revealDashboard(
                onMidTransition = { dashboard.restoreSystemBars() },
                onFinished = {
                    if (transitionOverlay === overlay) transitionOverlay = null
                    transitioning = false
                    dashboard.restoreSystemBars()
                },
            )
        }
    }

    private fun hideImmersiveBars() {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun currentSystemInsets(): Insets {
        val rootInsets = ViewCompat.getRootWindowInsets(window.decorView) ?: return Insets.NONE
        return rootInsets.getInsets(
            WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
        )
    }

    private suspend fun captureDashboardPixels(): Bitmap? =
        withTimeoutOrNull(PIXEL_COPY_TIMEOUT_MS) {
            suspendCancellableCoroutine { cont ->
                host.capturePixels(window, QueuedWork.handler) { bmp ->
                    if (cont.isActive) cont.resume(bmp) else bmp?.recycle()
                }
            }
        }

    private suspend fun captureWindowPixels(): Bitmap? = withTimeoutOrNull(PIXEL_COPY_TIMEOUT_MS) {
        val decor = window.decorView
        val width = decor.width
        val height = decor.height
        if (width <= 0 || height <= 0) return@withTimeoutOrNull null
        suspendCancellableCoroutine { cont ->
            val bitmap = createBitmap(width, height, Bitmap.Config.ARGB_8888)
            try {
                PixelCopy.request(
                    window,
                    bitmap,
                    { result ->
                        if (result == PixelCopy.SUCCESS && cont.isActive) {
                            cont.resume(bitmap)
                        } else {
                            bitmap.recycle()
                            if (cont.isActive) cont.resume(null)
                        }
                    },
                    QueuedWork.handler,
                )
            } catch (_: IllegalArgumentException) {
                bitmap.recycle()
                if (cont.isActive) cont.resume(null)
            }
        }
    }

    private companion object {
        const val PIXEL_COPY_TIMEOUT_MS = 120L
    }
}

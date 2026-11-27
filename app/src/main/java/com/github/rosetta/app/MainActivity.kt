package com.github.rosetta.app

import android.annotation.SuppressLint
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Rect
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.View
import android.view.accessibility.AccessibilityManager
import android.webkit.CookieManager
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebSettings
import android.webkit.WebView
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.graphics.Insets
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowLayoutInfo
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch

/** Hosts the bundled Arcane web dashboard inside a full-screen edge-to-edge WebView. */
class MainActivity : ComponentActivity() {
    private lateinit var rootContainer: FrameLayout
    private var launchScreen: DashboardLaunchView? = null
    private var page: ArcanePage? = null

    private var session: ArcaneBootstrap.Session? = null
    private var fileChooserCallback: ValueCallback<Array<Uri>>? = null
    private var lastInsetCssVars: Map<String, String> = emptyMap()
    private var lastHingeCssVars: Map<String, String> = emptyMap()
    private var lastPosture: String = "flat"
    private var systemInsets = Insets.NONE
    private var separatingHinge: Rect? = null

    private val fileChooserLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val uris = WebChromeClient.FileChooserParams.parseResult(result.resultCode, result.data)
        fileChooserCallback?.onReceiveValue(uris)
        fileChooserCallback = null
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        val transparent = SystemBarStyle.dark(Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = transparent, navigationBarStyle = transparent)
        updateBars(lightStatus = true, lightNavigation = true)

        rootContainer =
            FrameLayout(this).apply { setBackgroundResource(R.color.mascot_splash_background) }
        val opening =
            DashboardLaunchView(this, pageColor(), {
                updateBars(true, !isNightMode())
            }, ::startBootstrap)
        launchScreen = opening
        rootContainer.addView(opening)
        setContentView(rootContainer)
        // This SystemUI build can fail in onCopied() before it delivers the animated surface.
        if (Build.FINGERPRINT == SYSTEM_OWNED_SPLASH_BUILD) {
            splash.setKeepOnScreenCondition { session == null && opening.waitingForPanel }
        } else {
            splash.setOnExitAnimationListener(opening::takeSystemSplash)
        }
        observeInsets()
        observeFoldableLayout()
        registerBackNavigation()
        startBootstrap()
    }

    override fun onDestroy() {
        fileChooserCallback?.onReceiveValue(null)
        fileChooserCallback = null
        session?.close()
        session = null
        discardPage()
        super.onDestroy()
    }

    private fun pageColor() = getColor(
        if (isNightMode()) R.color.mascot_background_dark else R.color.mascot_background_light,
    )

    private fun discardPage() {
        page?.view?.let {
            rootContainer.removeView(it)
            it.destroy()
        }
        page = null
    }

    @SuppressLint("SetJavaScriptEnabled") // Arcane's Svelte SPA requires JS on loopback origin.
    private fun createPage(): ArcanePage {
        val webView = WebView(this)
        val document = ArcanePage(webView, ::viewportScript)
        webView.setBackgroundColor(pageColor())
        webView.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        webView.isFocusable = false
        CookieManager.getInstance().apply {
            setAcceptCookie(true)
            setAcceptThirdPartyCookies(webView, true)
        }
        webView.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = true
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            mediaPlaybackRequiresUserGesture = false
        }
        webView.webViewClient = document
        webView.webChromeClient = object : WebChromeClient() {
            override fun onShowFileChooser(
                view: WebView,
                callback: ValueCallback<Array<Uri>>,
                params: FileChooserParams,
            ): Boolean {
                fileChooserCallback?.onReceiveValue(null)
                fileChooserCallback = callback
                return try {
                    fileChooserLauncher.launch(params.createIntent())
                    true
                } catch (error: Throwable) {
                    Log.w(TAG, "Unable to open file chooser", error)
                    fileChooserCallback = null
                    false
                }
            }
        }
        rootContainer.addView(webView, 0)
        page = document
        return document
    }

    private fun startBootstrap() {
        val opening = checkNotNull(launchScreen)
        opening.begin(
            if (session ==
                null
            ) {
                R.string.status_starting_engine
            } else {
                R.string.status_opening_page
            },
        )
        lifecycleScope.launch {
            try {
                val (document, ready) = coroutineScope {
                    val binding = async(start = CoroutineStart.UNDISPATCHED) {
                        session ?: ArcaneBootstrap(this@MainActivity).ensureReady { label ->
                            runOnUiThread { opening.stage(label) }
                        }.also { session = it }
                    }
                    createPage() to binding.await()
                }
                opening.stage(R.string.status_opening_page)
                RosettaWebBridge(lifecycleScope, ready.engine, ready.docker, document::pageReported)
                    .attach(document.view, ready.origin)
                val frame = document.open(ready.landingUrl)
                opening.handOff(document.view, frame, { updateBars(!frame.dark, !frame.dark) }) {
                    rootContainer.removeView(opening)
                    launchScreen = null
                    document.view.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
                    document.view.isFocusableInTouchMode = true
                    if (frame.containers &&
                        getSystemService(AccessibilityManager::class.java).isTouchExplorationEnabled
                    ) {
                        document.view.requestFocus()
                        document.view.evaluateJavascript(FOCUS_TITLE, null)
                    }
                }
            } catch (error: Exception) {
                if (error is CancellationException &&
                    error !is TimeoutCancellationException
                ) {
                    throw error
                }
                Log.e(TAG, "Dashboard launch failed", error)
                discardPage()
                opening.failed(error)
            }
        }
    }

    private fun observeInsets() {
        ViewCompat.setOnApplyWindowInsetsListener(rootContainer) { _, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
            )
            val density = resources.displayMetrics.density.coerceAtLeast(1f)
            lastInsetCssVars = mapOf(
                "--rosetta-inset-top" to "${bars.top / density}px",
                "--rosetta-inset-bottom" to "${bars.bottom / density}px",
                "--rosetta-inset-left" to "${bars.left / density}px",
                "--rosetta-inset-right" to "${bars.right / density}px",
            )
            systemInsets = bars
            launchScreen?.setSafeArea(bars, separatingHinge)
            page?.updateViewport()
            insets
        }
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
        val fold = info.displayFeatures.filterIsInstance<FoldingFeature>().firstOrNull()
        val density = resources.displayMetrics.density.coerceAtLeast(1f)
        if (fold != null && fold.isSeparating) {
            val bounds = fold.bounds
            lastPosture = when (fold.orientation) {
                FoldingFeature.Orientation.VERTICAL -> "book"
                FoldingFeature.Orientation.HORIZONTAL -> "tabletop"
                else -> "flat"
            }
            lastHingeCssVars = mapOf(
                "--rosetta-hinge-left" to "${bounds.left / density}px",
                "--rosetta-hinge-width" to "${bounds.width() / density}px",
                "--rosetta-hinge-top" to "${bounds.top / density}px",
                "--rosetta-hinge-height" to "${bounds.height() / density}px",
            )
        } else {
            lastPosture = "flat"
            lastHingeCssVars = mapOf(
                "--rosetta-hinge-left" to "50%",
                "--rosetta-hinge-width" to "0px",
                "--rosetta-hinge-top" to "0px",
                "--rosetta-hinge-height" to "0px",
            )
        }
        separatingHinge = fold?.takeIf { it.isSeparating }?.bounds
        launchScreen?.setSafeArea(systemInsets, separatingHinge)
        page?.updateViewport()
    }

    private fun viewportScript() = buildString {
        append("const r=document.documentElement;")
        for ((name, value) in lastInsetCssVars + lastHingeCssVars) {
            append("r.style.setProperty('$name','$value');")
        }
        append("r.setAttribute('data-rosetta-posture','$lastPosture');")
    }

    private fun registerBackNavigation() {
        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    val webView = page?.view
                    if (launchScreen == null && webView != null && webView.canGoBack()) {
                        webView.goBack()
                    } else {
                        isEnabled = false
                        onBackPressedDispatcher.onBackPressed()
                        isEnabled = true
                    }
                }
            },
        )
    }

    private fun updateBars(lightStatus: Boolean, lightNavigation: Boolean) {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.isAppearanceLightStatusBars = lightStatus
        controller.isAppearanceLightNavigationBars = lightNavigation
    }

    private fun isNightMode(): Boolean =
        (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES

    private companion object {
        const val TAG = "MainActivity"
        const val SYSTEM_OWNED_SPLASH_BUILD =
            "Redmi/sunstone/sunstone:14/UKQ1.240624.001/OS2.0.6.0.UMQCNXM:user/release-keys"
        const val FOCUS_TITLE =
            "(()=>{const h=document.querySelector('main h1');if(h){h.tabIndex=-1;h.focus({preventScroll:true});}})()"
    }
}

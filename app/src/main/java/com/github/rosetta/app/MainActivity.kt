package com.github.rosetta.app

import android.annotation.SuppressLint
import android.content.Intent
import android.content.res.Configuration
import android.net.Uri
import android.os.Bundle
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.isVisible
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowLayoutInfo
import com.google.android.material.button.MaterialButton
import kotlinx.coroutines.launch

/** Hosts the bundled Arcane web dashboard inside a full-screen edge-to-edge WebView. */
class MainActivity : ComponentActivity() {
    private lateinit var rootContainer: FrameLayout
    private lateinit var webView: WebView
    private lateinit var loadingOverlay: LinearLayout
    private lateinit var progressBar: ProgressBar
    private lateinit var statusView: TextView
    private lateinit var retryButton: MaterialButton

    private var session: ArcaneBootstrap.Session? = null
    private var fileChooserCallback: ValueCallback<Array<Uri>>? = null
    private var lastInsetCssVars: Map<String, String> = emptyMap()
    private var lastHingeCssVars: Map<String, String> = emptyMap()
    private var lastPosture: String = "flat"
    private var pageLoaded = false

    private val fileChooserLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val uris = WebChromeClient.FileChooserParams.parseResult(result.resultCode, result.data)
        fileChooserCallback?.onReceiveValue(uris)
        fileChooserCallback = null
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        installSplashScreen()
        super.onCreate(savedInstanceState)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        updateSystemBarAppearance()

        buildViews()
        setContentView(rootContainer)
        configureWebView()
        observeInsets()
        observeFoldableLayout()
        registerBackNavigation()
        startBootstrap()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        updateSystemBarAppearance()
    }

    override fun onDestroy() {
        fileChooserCallback?.onReceiveValue(null)
        fileChooserCallback = null
        session?.close()
        session = null
        webView.destroy()
        super.onDestroy()
    }

    private fun buildViews() {
        val isNight = isNightMode()
        val bgColor = ContextCompat.getColor(
            this,
            if (isNight) R.color.mascot_background_dark else R.color.mascot_background_light,
        )
        val fgColor = ContextCompat.getColor(
            this,
            if (isNight) R.color.mascot_foreground_dark else R.color.mascot_foreground_light,
        )

        rootContainer = FrameLayout(this).apply {
            setBackgroundColor(bgColor)
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        webView = WebView(this).apply {
            setBackgroundColor(bgColor)
            visibility = View.INVISIBLE
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }

        val pad = dpToPx(24)
        progressBar = ProgressBar(this)
        statusView = TextView(this).apply {
            setTextColor(fgColor)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            gravity = Gravity.CENTER
            text = getString(R.string.app_name)
            setPadding(0, dpToPx(16), 0, dpToPx(16))
        }
        retryButton = MaterialButton(this).apply {
            setText(R.string.action_retry)
            isVisible = false
            setOnClickListener { startBootstrap() }
        }
        loadingOverlay = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(bgColor)
            setPadding(pad, pad, pad, pad)
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
            addView(progressBar)
            addView(statusView)
            addView(retryButton)
        }

        rootContainer.addView(webView)
        rootContainer.addView(loadingOverlay)
    }

    @SuppressLint("SetJavaScriptEnabled") // Arcane's Svelte SPA requires JS on loopback origin.
    private fun configureWebView() {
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
        webView.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(
                view: WebView,
                request: WebResourceRequest,
            ): Boolean {
                val url = request.url
                if (url.toString().startsWith(ArcaneBootstrap.ARCANE_ORIGIN)) return false
                if (url.scheme == "http" || url.scheme == "https") {
                    runCatching { startActivity(Intent(Intent.ACTION_VIEW, url)) }
                    return true
                }
                return false
            }

            override fun onPageFinished(view: WebView, url: String) {
                pageLoaded = true
                applyCssVariables()
                if (loadingOverlay.isVisible) {
                    webView.isVisible = true
                    loadingOverlay.isVisible = false
                }
            }
        }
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
    }

    private fun startBootstrap() {
        retryButton.isVisible = false
        progressBar.isVisible = true
        loadingOverlay.isVisible = true
        statusView.setText(R.string.status_starting_engine)

        lifecycleScope.launch {
            try {
                session?.close()
                session = null
                val ready = ArcaneBootstrap(this@MainActivity).ensureReady { messageRes ->
                    runOnUiThread { statusView.setText(messageRes) }
                }
                session = ready
                RosettaWebBridge(lifecycleScope, ready.engine, ready.docker)
                    .attach(webView, ready.origin)
                webView.loadUrl(ready.landingUrl)
            } catch (error: Throwable) {
                Log.e(TAG, "Arcane bootstrap failed", error)
                progressBar.isVisible = false
                retryButton.isVisible = true
                statusView.text = getString(
                    R.string.status_startup_failed,
                    error.message ?: error.javaClass.simpleName,
                )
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
            applyCssVariables()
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
        applyCssVariables()
    }

    private fun applyCssVariables() {
        if (!pageLoaded) return
        val vars = lastInsetCssVars + lastHingeCssVars
        val script = buildString {
            append("(function(){var r=document.documentElement;")
            for ((name, value) in vars) {
                append("r.style.setProperty('$name','$value');")
            }
            append("r.setAttribute('data-rosetta-posture','$lastPosture');")
            append("})();")
        }
        webView.evaluateJavascript(script, null)
    }

    private fun registerBackNavigation() {
        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    if (webView.canGoBack()) {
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

    private fun updateSystemBarAppearance() {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        val lightIcons = !isNightMode()
        controller.isAppearanceLightStatusBars = lightIcons
        controller.isAppearanceLightNavigationBars = lightIcons
    }

    private fun isNightMode(): Boolean =
        (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES

    private fun dpToPx(dp: Int): Int = (dp * resources.displayMetrics.density).toInt()

    private companion object {
        const val TAG = "MainActivity"
    }
}

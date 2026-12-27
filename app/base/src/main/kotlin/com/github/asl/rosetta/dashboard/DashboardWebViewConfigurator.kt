package com.github.asl.rosetta.dashboard

import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Rect
import android.os.Handler
import android.util.Log
import android.view.PixelCopy
import android.view.View
import android.view.Window
import android.view.accessibility.AccessibilityEvent
import android.webkit.WebSettings
import android.webkit.WebView
import androidx.compose.ui.graphics.toArgb
import androidx.core.graphics.createBitmap
import androidx.webkit.WebSettingsCompat
import androidx.webkit.WebViewFeature
import com.github.asl.rosetta.R
import com.github.asl.rosetta.ui.theme.RosettaTheme

/** Stateless WebView configuration, appearance, accessibility, and display fingerprint helpers. */
internal object DashboardWebViewConfigurator {
    data class ConfigFingerprint(
        val nightMode: Int,
        val densityDpi: Int,
        val fontScale: Float,
        val orientation: Int,
        val screenWidthDp: Int,
        val screenHeightDp: Int,
    ) {
        companion object {
            fun from(config: Configuration) = ConfigFingerprint(
                nightMode = config.uiMode and Configuration.UI_MODE_NIGHT_MASK,
                densityDpi = config.densityDpi,
                fontScale = config.fontScale,
                orientation = config.orientation,
                screenWidthDp = config.screenWidthDp,
                screenHeightDp = config.screenHeightDp,
            )
        }
    }

    // API 29-32 WebView (< 105) uses ForceDark APIs before ALGORITHMIC_DARKENING existed.
    @Suppress("DEPRECATION")
    fun disableAutoDarkening(settings: WebSettings) {
        if (WebViewFeature.isFeatureSupported(WebViewFeature.ALGORITHMIC_DARKENING)) {
            WebSettingsCompat.setAlgorithmicDarkeningAllowed(settings, false)
        } else if (WebViewFeature.isFeatureSupported(WebViewFeature.FORCE_DARK)) {
            if (WebViewFeature.isFeatureSupported(WebViewFeature.FORCE_DARK_STRATEGY)) {
                // Propagate prefers-color-scheme: dark to the web UI without algorithmic inversion.
                WebSettingsCompat.setForceDarkStrategy(
                    settings,
                    WebSettingsCompat.DARK_STRATEGY_WEB_THEME_DARKENING_ONLY,
                )
                WebSettingsCompat.setForceDark(settings, WebSettingsCompat.FORCE_DARK_AUTO)
            } else {
                WebSettingsCompat.setForceDark(settings, WebSettingsCompat.FORCE_DARK_OFF)
            }
        }
    }

    fun applyBackgroundColor(
        target: WebView,
        context: Context,
        state: DashboardHost.BrowserSurfaceState,
    ) {
        val color = if (state.schemeKnown) {
            RosettaTheme.tokensFor(state.dark, state.oled).page.toArgb()
        } else {
            context.getColor(R.color.dashboard_page)
        }
        target.setBackgroundColor(color)
    }

    fun applyInteractive(target: WebView, interactive: Boolean) {
        val importance = if (interactive) {
            View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
        } else {
            View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
        val changed = target.isFocusable != interactive ||
            target.importantForAccessibility != importance
        if (!changed) return
        target.importantForAccessibility = importance
        target.isFocusable = interactive
        target.isFocusableInTouchMode = interactive
        if (interactive && target.isAttachedToWindow) {
            target.sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
        }
    }

    /** Captures [target]'s rendered surface via [PixelCopy] into an `ARGB_8888` bitmap. */
    fun capturePixels(
        target: WebView?,
        window: Window,
        handler: Handler,
        onResult: (Bitmap?) -> Unit,
    ) {
        val current = target ?: return onResult(null)
        val width = current.width
        val height = current.height
        if (!current.isAttachedToWindow || width <= 0 || height <= 0) {
            onResult(null)
            return
        }
        val location = IntArray(2)
        current.getLocationInWindow(location)
        val sourceRect = Rect(location[0], location[1], location[0] + width, location[1] + height)
        val bitmap = createBitmap(width, height, Bitmap.Config.ARGB_8888)
        try {
            PixelCopy.request(
                window,
                sourceRect,
                bitmap,
                { result ->
                    if (result == PixelCopy.SUCCESS) {
                        onResult(bitmap)
                    } else {
                        bitmap.recycle()
                        Log.w(TAG, "PixelCopy failed with status $result")
                        onResult(null)
                    }
                },
                handler,
            )
        } catch (error: IllegalArgumentException) {
            bitmap.recycle()
            Log.w(TAG, "PixelCopy could not read window surface", error)
            onResult(null)
        }
    }

    private const val TAG = "DashboardBrowser"
}

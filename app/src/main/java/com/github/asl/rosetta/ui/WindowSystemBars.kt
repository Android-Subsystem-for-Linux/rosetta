package com.github.asl.rosetta.ui

import android.graphics.Color
import android.os.Build
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject

/** Single owner of the Activity's edge-to-edge configuration, system bar visibility, and insets. */
@ActivityScoped
class WindowSystemBars @Inject constructor(private val activity: ComponentActivity) {
    private val controller: WindowInsetsControllerCompat by lazy {
        WindowCompat.getInsetsController(activity.window, activity.window.decorView)
    }

    fun enableTransparentEdgeToEdge() {
        val window = activity.window
        // Configure edge-to-edge directly instead of androidx.activity.enableEdgeToEdge():
        // EdgeToEdge installs a DecorView child that re-runs EdgeToEdgeApi29 on every
        // configuration change (rotation, fontScale, uiMode) and resets
        // isNavigationBarContrastEnforced back to true for SystemBarStyle.auto, painting an
        // opaque white scrim behind the gesture bar.
        WindowCompat.setDecorFitsSystemWindows(window, false)
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
            } else {
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        // Needed on Android 10-14 (minSdk 29) for truly transparent bars without a system scrim.
        @Suppress("DEPRECATION")
        run {
            window.statusBarColor = Color.TRANSPARENT
            window.navigationBarColor = Color.TRANSPARENT
            window.isStatusBarContrastEnforced = false
            window.isNavigationBarContrastEnforced = false
        }
    }

    fun applyDashboardBars(dark: Boolean) {
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_DEFAULT
        controller.show(WindowInsetsCompat.Type.systemBars())
        syncAppearance(dark)
    }

    fun syncAppearance(dark: Boolean) {
        controller.isAppearanceLightStatusBars = !dark
        controller.isAppearanceLightNavigationBars = !dark
    }

    fun enterImmersive() {
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    fun currentInsets(): Insets {
        val rootInsets =
            ViewCompat.getRootWindowInsets(activity.window.decorView) ?: return Insets.NONE
        return rootInsets.getInsets(
            WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
        )
    }
}

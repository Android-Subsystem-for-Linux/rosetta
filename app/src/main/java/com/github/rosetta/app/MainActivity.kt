package com.github.rosetta.app

import android.annotation.SuppressLint
import android.graphics.Color
import android.os.Bundle
import android.view.KeyEvent
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.runtime.getValue
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.github.rosetta.app.dashboard.DashboardHost
import com.github.rosetta.app.dashboard.DashboardPrompts
import com.github.rosetta.app.dashboard.DashboardScreen
import com.github.rosetta.app.dashboard.launch.DashboardSnapshot
import com.github.rosetta.app.display.DisplayController
import com.github.rosetta.app.display.DisplayScreen
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

@AndroidEntryPoint
class MainActivity : ComponentActivity() {
    @Inject lateinit var host: DashboardHost

    private val model by viewModels<MainViewModel>()
    private val prompts = DashboardPrompts(this)
    private val snapshot = DashboardSnapshot()
    private var remote: DisplayController? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        val transparent = SystemBarStyle.dark(Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = transparent, navigationBarStyle = transparent)
        val dashboard = DashboardScreen(this, host, model, prompts, snapshot, splash)
        setContent {
            val target by model.display.collectAsStateWithLifecycle()
            val active = target
            if (active == null || dashboard.launching) {
                dashboard.Content()
            } else {
                DisplayScreen.Route(this, active, model, onController = { remote = it })
            }
        }
    }

    override fun onTopResumedActivityChanged(isTopResumedActivity: Boolean) {
        super.onTopResumedActivityChanged(isTopResumedActivity)
        snapshot.onTopResumedChanged(isTopResumedActivity)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        remote?.onWindowFocusChanged(hasFocus)
    }

    // SurfaceView must receive hardware keys even when a Compose input field owns focus.
    @SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean =
        remote?.dispatchKeyEvent(event) == true || super.dispatchKeyEvent(event)
}

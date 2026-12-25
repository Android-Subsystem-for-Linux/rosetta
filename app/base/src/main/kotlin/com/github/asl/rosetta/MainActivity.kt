package com.github.asl.rosetta

import android.content.res.Configuration
import android.os.Bundle
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.viewModels
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

/**
 * Sole manifest launcher Activity in `base`. When the optional `graphics` Split APK is installed,
 * [com.github.asl.foundation.split.SplitComponentFactory] instantiates `DisplayDashboardActivity`
 * directly via `ActivityOverride` SPI; otherwise Android falls back to this base Dashboard Activity.
 */
@AndroidEntryPoint
class MainActivity :
    ComponentActivity(),
    MainStageHost {
    @Inject override lateinit var stage: MainStage

    private val model by viewModels<MainViewModel>()

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        val root = FrameLayout(this).apply {
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        setContentView(root)
        stage.attach(root = root, model = model, splash = splash)
    }

    override fun onTopResumedActivityChanged(isTopResumedActivity: Boolean) {
        super.onTopResumedActivityChanged(isTopResumedActivity)
        stage.onTopResumedChanged(isTopResumedActivity)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        stage.onConfigurationChanged(newConfig)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        stage.onWindowFocusChanged(hasFocus)
    }
}

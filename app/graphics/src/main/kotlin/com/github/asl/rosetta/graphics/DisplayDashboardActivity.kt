package com.github.asl.rosetta.graphics

import android.content.res.Configuration
import android.os.Bundle
import androidx.activity.viewModels
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import com.github.asl.rosetta.DisplayStageExtension
import com.github.asl.rosetta.MainStage
import com.github.asl.rosetta.MainStageHost
import com.github.asl.rosetta.MainViewModel
import com.github.asl.sys.graphics.client.DisplayActivity
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

/**
 * Full-featured Dashboard + KMS Display Activity delivered in `split_graphics` and instantiated
 * by [DisplayActivityOverride] in place of `MainActivity` before `onCreate`.
 */
@AndroidEntryPoint
class DisplayDashboardActivity :
    DisplayActivity(),
    MainStageHost {
    @Inject override lateinit var stage: MainStage

    @Inject lateinit var displayExtension: DisplayStageExtension

    private val model by viewModels<MainViewModel>()

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        stage.attach(
            root = displayRoot,
            model = model,
            splash = splash,
            displayExtension = displayExtension,
        )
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

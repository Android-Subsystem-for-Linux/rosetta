package com.github.asl.rosetta.graphics

import android.os.Bundle
import androidx.core.splashscreen.SplashScreen
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import com.github.asl.rosetta.ActivityWindowDispatcher
import com.github.asl.rosetta.DisplayShellExtension
import com.github.asl.rosetta.MainFragment
import com.github.asl.rosetta.MainShellHost
import com.github.asl.sys.graphics.client.DisplayActivity
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

/**
 * Full-featured Dashboard + KMS Display shell Activity delivered in `split_graphics` and
 * instantiated by [DisplayActivityOverride] in place of `MainShellActivity` before `onCreate`.
 */
@AndroidEntryPoint
class DisplayShellActivity :
    DisplayActivity(),
    MainShellHost {
    @Inject lateinit var windowEvents: ActivityWindowDispatcher

    @Inject override lateinit var displayExtension: DisplayShellExtension

    override lateinit var splashScreen: SplashScreen
        private set

    override fun onCreate(savedInstanceState: Bundle?) {
        splashScreen = installSplashScreen()
        super.onCreate(savedInstanceState)
        MainFragment.install(this, displayRoot)
    }

    override fun onTopResumedActivityChanged(isTopResumedActivity: Boolean) {
        super.onTopResumedActivityChanged(isTopResumedActivity)
        windowEvents.dispatchTopResumedChanged(isTopResumedActivity)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        windowEvents.dispatchWindowFocusChanged(hasFocus)
    }
}

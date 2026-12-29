package com.github.asl.rosetta

import android.os.Bundle
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.core.splashscreen.SplashScreen
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.fragment.app.FragmentActivity
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

/**
 * Sole manifest launcher shell Activity in `base`. When the optional `graphics` Split APK is
 * installed, [com.github.asl.foundation.split.SplitComponentFactory] instantiates
 * `DisplayShellActivity` directly via `ActivityOverride` SPI; otherwise Android falls back to this
 * base shell Activity hosting [MainFragment].
 */
@AndroidEntryPoint
class MainShellActivity :
    FragmentActivity(),
    MainShellHost {
    @Inject lateinit var windowEvents: ActivityWindowDispatcher

    override lateinit var splashScreen: SplashScreen
        private set

    override fun onCreate(savedInstanceState: Bundle?) {
        splashScreen = installSplashScreen()
        super.onCreate(savedInstanceState)
        val root = FrameLayout(this).apply {
            id = R.id.main_fragment_container
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        setContentView(root)
        MainFragment.install(this, root)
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

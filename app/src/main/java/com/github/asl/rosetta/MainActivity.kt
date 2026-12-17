package com.github.asl.rosetta

import android.content.res.Configuration
import android.os.Bundle
import android.view.SurfaceHolder
import androidx.activity.viewModels
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import com.google.androidgamesdk.GameActivity
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject

@AndroidEntryPoint
class MainActivity : GameActivity() {
    @Inject lateinit var stage: MainStage

    private val model by viewModels<MainViewModel>()

    override fun onSetUpWindow() {
        // Omit GameActivity's default window.setFormat(PixelFormat.RGB_565) so Dashboard WebView
        // and Compose gradients retain full 32-bit RGBA_8888 fidelity (soft input mode is already
        // declared in AndroidManifest.xml).
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        stage.attach(
            root = findViewById(contentViewId),
            gameSurface = mSurfaceView,
            model = model,
            splash = splash,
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

    override fun surfaceCreated(holder: SurfaceHolder) {
        super.surfaceCreated(holder)
        val frame = holder.surfaceFrame
        stage.onSurfaceAvailable(holder.surface, frame.width(), frame.height())
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        super.surfaceChanged(holder, format, width, height)
        stage.onSurfaceAvailable(holder.surface, width, height)
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        stage.onSurfaceDestroyed()
        super.surfaceDestroyed(holder)
    }
}

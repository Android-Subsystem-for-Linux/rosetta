package com.github.rosetta.app

import android.content.Intent
import android.content.res.Configuration
import android.os.Bundle
import android.view.SurfaceHolder
import androidx.activity.viewModels
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import com.google.androidgamesdk.GameActivity
import dagger.hilt.android.AndroidEntryPoint
import java.util.UUID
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
        handleDisplayIntent(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleDisplayIntent(intent)
    }

    private fun handleDisplayIntent(intent: Intent?) {
        if (intent == null) return
        val hasDisplayExtra = intent.hasExtra(EXTRA_DISPLAY_CONTROL_TOKEN) ||
            intent.hasExtra(EXTRA_CLOSE_DISPLAY) ||
            intent.hasExtra(EXTRA_DISPLAY_CONTAINER_ID) ||
            intent.hasExtra(EXTRA_DISPLAY_CONTAINER_NAME)
        if (!hasDisplayExtra) return
        if (intent.getStringExtra(EXTRA_DISPLAY_CONTROL_TOKEN) == displayControlToken) {
            stage.handleIntent(intent)
        }
        intent.removeExtra(EXTRA_DISPLAY_CONTROL_TOKEN)
        intent.removeExtra(EXTRA_CLOSE_DISPLAY)
        intent.removeExtra(EXTRA_DISPLAY_CONTAINER_ID)
        intent.removeExtra(EXTRA_DISPLAY_CONTAINER_NAME)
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

    companion object {
        internal val displayControlToken: String = UUID.randomUUID().toString()
        internal const val EXTRA_DISPLAY_CONTROL_TOKEN =
            "com.github.rosetta.app.extra.DISPLAY_CONTROL_TOKEN"
        const val EXTRA_DISPLAY_CONTAINER_ID = "com.github.rosetta.app.extra.DISPLAY_CONTAINER_ID"
        const val EXTRA_DISPLAY_CONTAINER_NAME =
            "com.github.rosetta.app.extra.DISPLAY_CONTAINER_NAME"
        const val EXTRA_CLOSE_DISPLAY = "com.github.rosetta.app.extra.CLOSE_DISPLAY"
    }
}

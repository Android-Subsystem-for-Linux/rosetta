package com.github.rosetta.app

import android.app.Application
import android.util.Log
import com.github.rosetta.app.di.ProcessScope
import com.github.rosetta.startup.StartupEngine
import com.github.rosetta.startup.Triggers
import dagger.hilt.android.HiltAndroidApp
import javax.inject.Inject
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope

/**
 * Multi-process Application root. Dispatches process-filtered startup DAGs via [StartupEngine]:
 * the main UI process prewarms WebView + Arcane, `:supervisor` pre-opens Room DB + cleans asset
 * staging, while `:worker*` processes execute zero startup tasks.
 */
@HiltAndroidApp
class RosettaApplication : Application() {
    @Inject lateinit var startupEngine: StartupEngine

    @Inject @ProcessScope
    lateinit var processScope: CoroutineScope

    override fun onCreate() {
        super.onCreate()
        if (!isInstrumented()) {
            startupEngine.triggerAsync(processScope, Triggers.STARTUP).invokeOnCompletion { error ->
                if (error != null && error !is CancellationException) {
                    Log.w(TAG, "Deferred prewarm failure to active component", error)
                }
            }
        }
    }

    private fun isInstrumented(): Boolean =
        runCatching { Class.forName(TEST_RUNNER_CLASS, false, classLoader) }.isSuccess

    private companion object {
        const val TAG = "RosettaApplication"
        const val TEST_RUNNER_CLASS = "androidx.test.runner.AndroidJUnitRunner"
    }
}

package com.github.asl.rosetta

import android.app.Application
import android.util.Log
import com.github.asl.rosetta.di.ProcessScope
import com.github.asl.startup.StartupEngine
import com.github.asl.startup.Triggers
import dagger.hilt.android.HiltAndroidApp
import javax.inject.Inject
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope

/**
 * Multi-process Application root. Dispatches process-filtered startup DAGs via [StartupEngine]:
 * the main UI process prewarms WebView, `:webui`, and `:supervisor`, `:supervisor` pre-opens Room
 * DB and asynchronously prunes orphan `ZstdBundle` directories, while `:webui` and `:employee*`
 * processes execute zero startup tasks.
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

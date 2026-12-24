package com.github.asl.rosetta.dashboard

import android.content.Context
import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import com.github.asl.process.ZstdBundleStartupTasks
import com.github.asl.rosetta.R
import com.github.asl.rosetta.arcane.ArcaneBootstrap
import com.github.asl.rosetta.dashboard.launch.DashboardLaunchState
import com.github.asl.startup.FailurePolicy
import com.github.asl.startup.Processes
import com.github.asl.startup.Task
import com.github.asl.startup.Trigger
import com.github.asl.startup.Triggers
import dagger.hilt.android.qualifiers.ApplicationContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withContext

/**
 * Compile-time startup DAG for the main UI process.
 *
 * Four independent root tasks (`preferences`, `arcane_config`, `dashboard_browser`,
 * `boss_engine`) fan out concurrently at `Application.onCreate()`: WebView provider warmup
 * runs in parallel with backend bring-up (`loopback_default_ip`, `arcane_container` ->
 * `arcane_sign_in`), converging at `dashboard_load`.
 */
object DashboardStartupTasks {
    const val TASK_PREFERENCES = "preferences"
    const val TASK_ARCANE_CONFIG = "arcane_config"
    const val TASK_BOSS_ENGINE = "boss_engine"
    const val TASK_DASHBOARD_BROWSER = "dashboard_browser"
    const val TASK_LOOPBACK_DEFAULT_IP = "loopback_default_ip"
    const val TASK_ARCANE_CONTAINER = "arcane_container"
    const val TASK_ARCANE_SIGN_IN = "arcane_sign_in"
    const val TASK_DASHBOARD_LOAD = "dashboard_load"

    @Task(name = TASK_PREFERENCES, failurePolicy = FailurePolicy.ISOLATE)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun warmPreferences(dataStore: DataStore<Preferences>): Preferences =
        withContext(Dispatchers.IO) {
            dataStore.data.first()
        }

    @Task(name = TASK_ARCANE_CONFIG)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun loadArcaneConfig(arcaneBootstrap: ArcaneBootstrap): ArcaneBootstrap.LaunchConfig =
        withContext(Dispatchers.IO) {
            arcaneBootstrap.loadLaunchConfig()
        }

    @Task(name = TASK_DASHBOARD_BROWSER)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun warmDashboardBrowser(
        @ApplicationContext context: Context,
        host: DashboardHost,
    ): DashboardBrowser = withContext(Dispatchers.Main.immediate) {
        host.createBrowser(context)
    }

    @Task(name = TASK_BOSS_ENGINE, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun connectBossEngine(
        arcaneBootstrap: ArcaneBootstrap,
        launchState: DashboardLaunchState,
    ): ArcaneBootstrap.EngineConnection = withContext(Dispatchers.IO) {
        launchState.stage(R.string.status_starting_engine)
        arcaneBootstrap.connectEngine()
    }

    @Task(
        name = TASK_LOOPBACK_DEFAULT_IP,
        failurePolicy = FailurePolicy.ISOLATE,
        retryOnFailure = true,
    )
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun ensureLoopbackDefaultIp(
        @Task(TASK_BOSS_ENGINE) connection: ArcaneBootstrap.EngineConnection,
        arcaneBootstrap: ArcaneBootstrap,
    ) = withContext(Dispatchers.IO) {
        arcaneBootstrap.ensureLoopbackDefaultIp(connection.engine)
    }

    @Task(name = TASK_ARCANE_CONTAINER, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun ensureArcaneContainer(
        @Task(TASK_BOSS_ENGINE) connection: ArcaneBootstrap.EngineConnection,
        @Task(TASK_ARCANE_CONFIG) config: ArcaneBootstrap.LaunchConfig,
        arcaneBootstrap: ArcaneBootstrap,
        launchState: DashboardLaunchState,
    ): ArcaneBootstrap.Session = withContext(Dispatchers.IO) {
        arcaneBootstrap.ensureContainerReady(
            connection = connection,
            config = config,
            onStatus = launchState::stage,
            onProgress = launchState::progress,
        )
    }

    @Task(name = TASK_ARCANE_SIGN_IN, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun signInArcane(
        @Task(TASK_ARCANE_CONTAINER) session: ArcaneBootstrap.Session,
        @Task(TASK_DASHBOARD_BROWSER) browser: DashboardBrowser,
        launchState: DashboardLaunchState,
    ): ArcaneBootstrap.Session {
        launchState.stage(R.string.status_signing_in)
        session.signIn(browser.cookieManager)
        return session
    }

    @Task(name = TASK_DASHBOARD_LOAD, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun loadDashboard(
        @Task(TASK_ARCANE_SIGN_IN) session: ArcaneBootstrap.Session,
        @Task(TASK_DASHBOARD_BROWSER) browser: DashboardBrowser,
        @Suppress("UnusedParameter")
        @Task(ZstdBundleStartupTasks.TASK_EXTRACT)
        zstdBundles: Unit,
        host: DashboardHost,
        launchState: DashboardLaunchState,
    ): DashboardBridge = withContext(Dispatchers.Main.immediate) {
        launchState.stage(R.string.status_opening_page)
        host.loadDashboard(session, browser)
    }
}

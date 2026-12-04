package com.github.rosetta.app

import android.content.Context
import com.github.rosetta.startup.FailurePolicy
import com.github.rosetta.startup.Processes
import com.github.rosetta.startup.Task
import com.github.rosetta.startup.Trigger
import com.github.rosetta.startup.Triggers
import dagger.hilt.android.qualifiers.ApplicationContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.mozilla.geckoview.GeckoRuntime
import org.mozilla.geckoview.GeckoWebExecutor
import org.mozilla.geckoview.WebExtension

/**
 * Compile-time startup DAG for the main UI process.
 *
 * Four independent root tasks (`preferences`, `arcane_config`, `gecko_runtime`,
 * `supervisor_engine`) fan out concurrently at `Application.onCreate()`, followed by parallel
 * Gecko warmup (`bridge_extension`, `dashboard_browser`) and backend bring-up
 * (`loopback_default_ip`, `arcane_container` -> `arcane_sign_in`), converging at `dashboard_load`.
 */
object DashboardStartupTasks {
    const val TASK_PREFERENCES = "preferences"
    const val TASK_ARCANE_CONFIG = "arcane_config"
    const val TASK_GECKO_RUNTIME = "gecko_runtime"
    const val TASK_SUPERVISOR_ENGINE = "supervisor_engine"
    const val TASK_BRIDGE_EXTENSION = "bridge_extension"
    const val TASK_DASHBOARD_BROWSER = "dashboard_browser"
    const val TASK_LOOPBACK_DEFAULT_IP = "loopback_default_ip"
    const val TASK_ARCANE_CONTAINER = "arcane_container"
    const val TASK_ARCANE_SIGN_IN = "arcane_sign_in"
    const val TASK_DASHBOARD_LOAD = "dashboard_load"

    @Task(name = TASK_PREFERENCES, failurePolicy = FailurePolicy.ISOLATE)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun warmPreferences(
        displayPreferences: DisplayPreferences,
    ): DisplayPreferences.Snapshot = withContext(Dispatchers.IO) {
        displayPreferences.load()
    }

    @Task(name = TASK_ARCANE_CONFIG)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun loadArcaneConfig(arcaneBootstrap: ArcaneBootstrap): ArcaneBootstrap.LaunchConfig =
        withContext(Dispatchers.IO) {
            arcaneBootstrap.loadLaunchConfig()
        }

    @Task(name = TASK_GECKO_RUNTIME)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun createGeckoRuntime(@ApplicationContext context: Context): GeckoRuntime =
        withContext(Dispatchers.Main.immediate) {
            DashboardBrowser.createRuntime(context)
        }

    @Task(name = TASK_SUPERVISOR_ENGINE, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun connectSupervisorEngine(
        arcaneBootstrap: ArcaneBootstrap,
        launchState: DashboardLaunchState,
    ): ArcaneBootstrap.EngineConnection = withContext(Dispatchers.IO) {
        launchState.stage(R.string.status_starting_engine)
        arcaneBootstrap.connectEngine()
    }

    @Task(name = TASK_BRIDGE_EXTENSION, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun installBridgeExtension(
        @Task(TASK_GECKO_RUNTIME) runtime: GeckoRuntime,
    ): WebExtension = withContext(Dispatchers.Main.immediate) {
        DashboardBrowser.installExtension(runtime)
    }

    @Task(name = TASK_DASHBOARD_BROWSER)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun warmDashboardBrowser(
        @Task(TASK_GECKO_RUNTIME) runtime: GeckoRuntime,
        host: DashboardHost,
    ): DashboardBrowser = withContext(Dispatchers.Main.immediate) {
        host.createBrowser(runtime)
    }

    @Task(
        name = TASK_LOOPBACK_DEFAULT_IP,
        failurePolicy = FailurePolicy.ISOLATE,
        retryOnFailure = true,
    )
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun ensureLoopbackDefaultIp(
        @Task(TASK_SUPERVISOR_ENGINE) connection: ArcaneBootstrap.EngineConnection,
        arcaneBootstrap: ArcaneBootstrap,
    ) = withContext(Dispatchers.IO) {
        arcaneBootstrap.ensureLoopbackDefaultIp(connection.engine)
    }

    @Task(name = TASK_ARCANE_CONTAINER, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun ensureArcaneContainer(
        @Task(TASK_SUPERVISOR_ENGINE) connection: ArcaneBootstrap.EngineConnection,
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
        @Task(TASK_GECKO_RUNTIME) runtime: GeckoRuntime,
        launchState: DashboardLaunchState,
    ): ArcaneBootstrap.Session {
        launchState.stage(R.string.status_signing_in)
        session.signIn(GeckoWebExecutor(runtime))
        return session
    }

    @Task(name = TASK_DASHBOARD_LOAD, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun loadDashboard(
        @Task(TASK_ARCANE_SIGN_IN) session: ArcaneBootstrap.Session,
        @Task(TASK_BRIDGE_EXTENSION) extension: WebExtension,
        @Task(TASK_DASHBOARD_BROWSER) browser: DashboardBrowser,
        host: DashboardHost,
        launchState: DashboardLaunchState,
    ): DashboardBridge = withContext(Dispatchers.Main.immediate) {
        launchState.stage(R.string.status_opening_page)
        host.loadDashboard(session, browser, extension)
    }
}

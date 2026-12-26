package com.github.asl.rosetta.dashboard

import android.content.Context
import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import com.github.asl.rosetta.R
import com.github.asl.rosetta.dashboard.launch.DashboardLaunchState
import com.github.asl.rosetta.webui.WebUiClient
import com.github.asl.rosetta.webui.WebUiControl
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
 * `preferences`, `dashboard_browser`, `webui_connect`, and `supervisor_engine` fan out
 * concurrently at `Application.onCreate()`: WebView warmup and the standalone `:webui` service
 * bind run in parallel with `:supervisor` / `engine` startup, converging at `webui_ready` and
 * `dashboard_load`.
 */
object DashboardStartupTasks {
    const val TASK_PREFERENCES = "preferences"
    const val TASK_DASHBOARD_BROWSER = "dashboard_browser"
    const val TASK_WEBUI_CONNECT = "webui_connect"
    const val TASK_SUPERVISOR_ENGINE = "supervisor_engine"
    const val TASK_LOOPBACK_DEFAULT_IP = "loopback_default_ip"
    const val TASK_WEBUI_READY = "webui_ready"
    const val TASK_DASHBOARD_LOAD = "dashboard_load"

    @Task(name = TASK_PREFERENCES, failurePolicy = FailurePolicy.ISOLATE)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun warmPreferences(dataStore: DataStore<Preferences>): Preferences =
        withContext(Dispatchers.IO) {
            dataStore.data.first()
        }

    @Task(name = TASK_DASHBOARD_BROWSER)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun warmDashboardBrowser(
        @ApplicationContext context: Context,
        host: DashboardHost,
    ): DashboardBrowser = withContext(Dispatchers.Main.immediate) {
        host.createBrowser(context)
    }

    @Task(name = TASK_WEBUI_CONNECT, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun connectWebUi(): WebUiControl = withContext(Dispatchers.IO) {
        WebUiClient.connect()
    }

    @Task(name = TASK_SUPERVISOR_ENGINE, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun connectSupervisorEngine(
        host: DashboardHost,
        launchState: DashboardLaunchState,
    ): DashboardHost.EngineConnection = withContext(Dispatchers.IO) {
        launchState.stage(R.string.status_starting_engine)
        host.connectEngine()
    }

    @Task(
        name = TASK_LOOPBACK_DEFAULT_IP,
        failurePolicy = FailurePolicy.ISOLATE,
        retryOnFailure = true,
    )
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun ensureLoopbackDefaultIp(
        @Task(TASK_SUPERVISOR_ENGINE) connection: DashboardHost.EngineConnection,
        host: DashboardHost,
    ) = withContext(Dispatchers.IO) {
        host.ensureLoopbackDefaultIp(connection.engine)
    }

    @Task(name = TASK_WEBUI_READY, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun startWebUi(
        @Task(TASK_WEBUI_CONNECT) webUi: WebUiControl,
        @Task(TASK_SUPERVISOR_ENGINE) connection: DashboardHost.EngineConnection,
        host: DashboardHost,
        launchState: DashboardLaunchState,
    ): DashboardHost.Session = withContext(Dispatchers.IO) {
        launchState.stage(R.string.status_starting_dashboard)
        host.startWebUi(webUi, connection)
    }

    @Task(name = TASK_DASHBOARD_LOAD, retryOnFailure = true)
    @Trigger(Triggers.STARTUP, processes = [Processes.MAIN])
    suspend fun loadDashboard(
        @Task(TASK_WEBUI_READY) session: DashboardHost.Session,
        @Task(TASK_DASHBOARD_BROWSER) browser: DashboardBrowser,
        host: DashboardHost,
        launchState: DashboardLaunchState,
    ): DashboardBridge = withContext(Dispatchers.Main.immediate) {
        launchState.stage(R.string.status_opening_page)
        host.loadDashboard(session, browser)
    }
}

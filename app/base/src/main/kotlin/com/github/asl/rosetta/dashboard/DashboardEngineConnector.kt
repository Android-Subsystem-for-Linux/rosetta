package com.github.asl.rosetta.dashboard

import com.github.asl.process.Supervisor
import com.github.asl.process.SupervisorClient
import com.github.asl.sys.engine.EngineControl
import com.github.asl.sys.engine.EngineControlBinder
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeout

/**
 * Acquires and tracks the active `:supervisor` / `engine` Binder lease for [DashboardHost].
 */
internal class DashboardEngineConnector {
    private val connectionLock = Any()
    private var connectionGeneration = 0L
    private var activeConnection: DashboardHost.EngineConnection? = null

    suspend fun connect(): DashboardHost.EngineConnection {
        val generation = synchronized(connectionLock) { connectionGeneration }
        val lease = SupervisorClient.acquire(startForeground = true)
        val connection = try {
            val supervisor = withTimeout(ENGINE_TIMEOUT) { lease.awaitSupervisor() }
            val engine = awaitEngine(supervisor)
            DashboardHost.EngineConnection(
                supervisor = supervisor,
                engine = engine,
                socketPath = engine.socketPath(),
                supervisorLease = lease,
            )
        } catch (error: Throwable) {
            lease.close()
            throw error
        }
        val stale: DashboardHost.EngineConnection?
        val superseded: Boolean
        synchronized(connectionLock) {
            if (connectionGeneration != generation) {
                superseded = true
                stale = connection
            } else {
                superseded = false
                stale = activeConnection
                activeConnection = connection
            }
        }
        runCatching { stale?.close() }.onFailure {}
        if (superseded) {
            throw CancellationException("Engine connection invalidated during retry")
        }
        return connection
    }

    fun release() {
        val previous = synchronized(connectionLock) {
            connectionGeneration++
            activeConnection.also { activeConnection = null }
        }
        runCatching { previous?.close() }.onFailure {}
    }

    private suspend fun awaitEngine(supervisor: Supervisor): EngineControl =
        withTimeout(ENGINE_TIMEOUT) {
            var interval = POLL_INITIAL_INTERVAL
            var endpoint = supervisor.find(ENGINE_ROLE_NAME)?.endpoint
            while (endpoint == null) {
                delay(interval)
                interval = nextPollInterval(interval)
                endpoint = supervisor.find(ENGINE_ROLE_NAME)?.endpoint
            }
            EngineControlBinder.asClient(endpoint)
        }

    private fun nextPollInterval(current: Duration): Duration =
        (current * 2).coerceAtMost(POLL_MAX_INTERVAL)

    private companion object {
        const val ENGINE_ROLE_NAME = "engine"
        val POLL_INITIAL_INTERVAL = 25.milliseconds
        val POLL_MAX_INTERVAL = 250.milliseconds
        val ENGINE_TIMEOUT = 45.seconds
    }
}

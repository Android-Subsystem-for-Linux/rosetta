package com.github.rosetta.workers

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.Process
import android.util.Log
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.workers.parcel.WorkerConnection
import com.github.rosetta.workers.parcel.WorkerDescription
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking

@RosettaProcess(count = 512, name = "worker")
open class WorkerService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val ending = AtomicBoolean(false)
    private lateinit var launch: WorkerLaunch
    private lateinit var roleResult: Deferred<Role<*, *>>

    @Volatile private var role: Role<*, *>? = null

    override fun onBind(intent: Intent?): IBinder? {
        @Suppress("DEPRECATION") // The typed Parcelable overload requires API 33.
        val requested = intent?.getParcelableExtra<WorkerLaunch>(WorkerManager.EXTRA_LAUNCH)
            ?: return null
        if (frozenLaunch != null && frozenLaunch != requested) return null
        if (!::launch.isInitialized) initialize(requested)
        return management
    }

    private fun initialize(requested: WorkerLaunch) {
        launch = requested
        frozenLaunch = requested
        roleResult = scope.async(start = CoroutineStart.LAZY) {
            val factory = RoleFactoryRegistry.get(requested.role)
            val environment = WorkerEnvironment(
                this@WorkerService,
                requested,
                scope,
                ::terminate,
                this@WorkerService.javaClass,
            )
            val selected = factory.instantiate(requested.arguments, environment)
            role = selected
            check(!ending.get()) { "Worker is stopping" }
            selected.bound()
            selected
        }
    }

    private val management = object : IWorker.Stub() {
        override fun connect(): WorkerConnection {
            check(Binder.getCallingUid() == applicationInfo.uid)
            return runBlocking(scope.coroutineContext.minusKey(Job)) {
                val selected = roleResult.await()
                check(!ending.get()) { "Worker is stopping" }
                WorkerConnection(
                    WorkerDescription(launch, instanceToken, Process.myPid(), Process.myUid()),
                    selected.endpoint.asBinder(),
                )
            }
        }

        override fun stop(expectedId: WorkerId) {
            check(Binder.getCallingUid() == applicationInfo.uid)
            if (!::launch.isInitialized || launch.id != expectedId) return
            terminate()
        }
    }

    private fun terminate() {
        if (!ending.compareAndSet(false, true)) return
        scope.launch {
            try {
                runCatching {
                    if (::roleResult.isInitialized) roleResult.cancelAndJoin()
                    role?.close()
                }.onFailure { error -> Log.e(TAG, "Role shutdown failed", error) }
            } finally {
                scope.cancel()
                stopSelf()
                Process.killProcess(Process.myPid())
            }
        }
    }

    override fun onDestroy() {
        terminate()
        super.onDestroy()
    }

    private companion object {
        const val TAG = "RosettaWorker"
        val instanceToken: String = UUID.randomUUID().toString()
        var frozenLaunch: WorkerLaunch? = null
    }
}

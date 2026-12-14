package com.github.rosetta.worker

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.Process
import android.system.Os
import android.system.OsConstants
import android.util.Log
import androidx.core.content.IntentCompat
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.worker.annotations.RosettaProcess
import com.github.rosetta.worker.di.WorkerEntryPoint
import com.github.rosetta.worker.parcel.WorkerConnection
import com.github.rosetta.worker.parcel.WorkerDescription
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerLaunch
import com.github.rosetta.worker.parcel.WorkerRef
import dagger.hilt.android.EntryPointAccessors
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

@RosettaProcess(count = 512, name = "worker")
open class WorkerService : ComponentService() {
    // Base of 512 KSP-generated subclasses; use Hilt @EntryPoint instead of @AndroidEntryPoint.
    private val entryPoint by lazy {
        EntryPointAccessors.fromApplication(applicationContext, WorkerEntryPoint::class.java)
    }
    private val scope by lazy {
        CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO)
    }

    private data class BoundRole(val role: Role<*, *>, val endpointBinder: IBinder)

    private val ending = AtomicBoolean(false)
    private lateinit var launch: WorkerLaunch
    private lateinit var roleResult: Deferred<BoundRole>

    @Volatile
    private var role: Role<*, *>? = null

    @Volatile
    private var selfHold: AutoCloseable? = null

    override fun onCreate() {
        // Zygote leaves apps that are neither debuggable nor profileable non-dumpable, and
        // then /proc/self/auxv is unreadable. Go loaded as a library finds its vDSO and CPU
        // features only there, and gVisor reads the HWCAP it passes to guests from it.
        Os.prctl(OsConstants.PR_SET_DUMPABLE, 1, 0, 0, 0)
        super.onCreate()
    }

    override fun onBind(intent: Intent?): IBinder? {
        val requested = intent?.let {
            IntentCompat.getParcelableExtra(
                it,
                WorkerManager.EXTRA_LAUNCH,
                WorkerLaunch::class.java,
            )
        } ?: return null
        if (frozenLaunch != null && frozenLaunch != requested) return null
        if (!::launch.isInitialized) initialize(requested)
        return management
    }

    private fun initialize(requested: WorkerLaunch) {
        launch = requested
        frozenLaunch = requested
        roleResult = scope.async(start = CoroutineStart.LAZY) {
            val roles = entryPoint.roleFactoryRegistry()
            val factory = roles.get(requested.role)
            val environment = WorkerEnvironment(
                context = this@WorkerService,
                launch = requested,
                scope = scope,
                roles = roles,
                terminate = ::terminate,
            )
            val (selected, endpointBinder) = factory.instantiateBound(
                requested.arguments,
                environment,
            )
            role = selected
            check(!ending.get()) { "Worker is stopping" }
            if (selected.retainSelf) {
                selfHold = retainSelf(requested)
            }
            selected.bound()
            check(!ending.get()) { "Worker is stopping" }
            BoundRole(selected, endpointBinder)
        }
    }

    private fun retainSelf(requested: WorkerLaunch): AutoCloseable {
        val connection = object : ServiceConnection, AutoCloseable {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                // This binding keeps AMS importance; business calls use the role's endpoint.
            }

            override fun onServiceDisconnected(name: ComponentName) {
                // A terminating process has no local endpoint to recover.
            }

            override fun close() {
                unbindService(this)
            }
        }
        val intent = Intent(this, javaClass).putExtra(WorkerManager.EXTRA_LAUNCH, requested)
        check(bindService(intent, connection, Context.BIND_AUTO_CREATE)) {
            "Worker self-binding rejected"
        }
        return connection
    }

    private val management: IBinder by lazy {
        WorkerControlBinder.asBinder(
            object : WorkerControl {
                override suspend fun connect(): WorkerConnection {
                    val active = activeRole()
                    return WorkerConnection(
                        WorkerDescription(launch, instanceToken, Process.myPid(), Process.myUid()),
                        active.endpointBinder,
                    )
                }

                override suspend fun attachHost(host: WorkerHost) {
                    activeRole().role.attachHost(host)
                }

                override suspend fun children(): List<WorkerRef> = activeRole().role.children()

                override suspend fun trim() {
                    activeRole().role.trim()
                }

                override fun stop(expectedId: WorkerId) {
                    if (!::launch.isInitialized || launch.id != expectedId) return
                    terminate()
                }
            },
            scope,
        )
    }

    private suspend fun activeRole(): BoundRole {
        val selected = roleResult.await()
        check(!ending.get()) { "Worker is stopping" }
        return selected
    }

    private fun terminate() {
        if (!ending.compareAndSet(false, true)) return
        lifecycleScope.launch(start = CoroutineStart.UNDISPATCHED) {
            withContext(NonCancellable + Dispatchers.IO) { closeRole() }
        }
    }

    private suspend fun closeRole() {
        try {
            runCatching {
                withTimeout(SHUTDOWN_TIMEOUT) {
                    if (::roleResult.isInitialized) roleResult.cancelAndJoin()
                    try {
                        role?.close()
                    } finally {
                        selfHold?.close()
                        selfHold = null
                    }
                }
            }.onFailure { error -> Log.e(TAG, "Role shutdown failed", error) }
        } finally {
            stopSelf()
            Process.killProcess(Process.myPid())
        }
    }

    override fun onDestroy() {
        terminate()
        super.onDestroy()
    }

    private companion object {
        val SHUTDOWN_TIMEOUT = 30.seconds
        const val TAG = "RosettaWorker"
        val instanceToken: String = UUID.randomUUID().toString()
        var frozenLaunch: WorkerLaunch? = null
    }
}

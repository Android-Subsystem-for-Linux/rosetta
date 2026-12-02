package com.github.rosetta.arch

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import com.github.rosetta.arch.parcel.WorkerLaunch
import kotlinx.coroutines.CoroutineScope

class WorkerEnvironment internal constructor(
    val context: Context,
    val launch: WorkerLaunch,
    val scope: CoroutineScope,
    val terminate: () -> Unit,
    private val component: Class<out WorkerService>,
) {
    /** A Worker that must outlive a Supervisor restart retains its own Service until it closes. */
    fun retainSelf(): AutoCloseable {
        val connection = object : ServiceConnection, AutoCloseable {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                // This binding keeps AMS importance; business calls use the role's endpoint.
            }

            override fun onServiceDisconnected(name: ComponentName) {
                // A terminating process has no local endpoint to recover.
            }

            override fun close() {
                context.unbindService(this)
            }
        }
        val intent = Intent(context, component).putExtra(WorkerManager.EXTRA_LAUNCH, launch)
        check(context.bindService(intent, connection, Context.BIND_AUTO_CREATE)) {
            "Worker self-binding rejected"
        }
        return connection
    }
}

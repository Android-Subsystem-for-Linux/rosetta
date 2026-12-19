package com.github.asl.process

import android.content.Context
import androidx.lifecycle.LifecycleOwner
import com.github.asl.parcel.process.EmployeeLaunch
import kotlinx.coroutines.CoroutineScope

class EmployeeEnvironment internal constructor(
    val context: Context,
    val lifecycleOwner: LifecycleOwner,
    val launch: EmployeeLaunch,
    val scope: CoroutineScope,
    val trades: TradeFactoryRegistry,
    val terminate: () -> Unit,
    private val hostBridge: EmployeeHostBridge = EmployeeHostBridge(),
    private val onIdleStateChanged: () -> Unit = {},
) {
    /**
     * Leases Android [android.content.pm.ServiceInfo] `FOREGROUND_SERVICE_TYPE_*` flags from
     * [BossService]. Safe to call early during [Trade.bound] (awaits initial host attachment).
     * Active leases are replayed automatically if Boss restarts; [onRevoked] runs if replay is
     * denied by the system.
     */
    suspend fun acquireForegroundService(
        typeMask: Int,
        onRevoked: (() -> Unit)? = null,
    ): ForegroundLease? = hostBridge.acquireForegroundService(typeMask, onRevoked)

    /** Notifies [EmployeeService] that [Trade.isIdle] may have transitioned. */
    fun notifyIdleStateChanged() {
        onIdleStateChanged()
    }
}

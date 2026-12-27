package com.github.asl.sys.sentry

import android.util.Log
import com.github.asl.container.ContainerDriver
import com.github.asl.container.ContainerDriverRegistry
import com.github.asl.container.DriverPlan
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.process.EmployeeFactoryRegistry
import com.github.asl.process.EmployeeHost
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/**
 * Tracks per-container and shared-singleton driver acquisitions across root and
 * shared-network subcontainer lifecycles, rolling them back in reverse order on
 * failure, destruction, or Sentry shutdown.
 */
internal class SubcontainerDriverTracker(
    private val drivers: ContainerDriverRegistry,
    private val factories: EmployeeFactoryRegistry,
    private val children: SentryChildBindings,
) {
    internal class Prepared(
        val supervisorHost: EmployeeHost?,
        val spawnedAuxiliaryIds: MutableList<EmployeeId> = mutableListOf(),
        val readySingletons: MutableList<ContainerDriver> = mutableListOf(),
    ) {
        val isEmpty: Boolean
            get() = spawnedAuxiliaryIds.isEmpty() && readySingletons.isEmpty()
    }

    private val active = ConcurrentHashMap<String, Prepared>()

    suspend fun prepare(
        containerId: String,
        annotations: Map<String, String>,
        supervisorHost: EmployeeHost?,
    ): Prepared {
        val plans = drivers.planAll(containerId, annotations, isSubcontainer = true)
        if (plans.isEmpty()) return Prepared(null)
        val host = checkNotNull(supervisorHost) { "Sentry has no Supervisor host" }
        val prepared = Prepared(host)
        try {
            executePlans(
                containerId = containerId,
                plans = plans,
                supervisorHost = host,
                spawnedAuxiliaryIds = prepared.spawnedAuxiliaryIds,
                readySingletons = prepared.readySingletons,
            )
        } catch (error: Throwable) {
            rollback(containerId, prepared)
            throw error
        }
        return prepared
    }

    fun commit(containerId: String, prepared: Prepared) {
        if (!prepared.isEmpty) {
            active[containerId] = prepared
        }
    }

    suspend fun rollback(containerId: String, prepared: Prepared) {
        val host = prepared.supervisorHost ?: return
        rollbackDrivers(
            containerId = containerId,
            supervisorHost = host,
            spawnedAuxiliaryIds = prepared.spawnedAuxiliaryIds,
            readySingletons = prepared.readySingletons,
        )
    }

    suspend fun release(containerId: String) {
        val prepared = active.remove(containerId) ?: return
        rollback(containerId, prepared)
    }

    suspend fun drainAll() {
        val ids = active.keys.toList()
        for (id in ids) {
            release(id)
        }
    }

    suspend fun executePlans(
        containerId: String,
        plans: List<Pair<ContainerDriver, DriverPlan>>,
        supervisorHost: EmployeeHost,
        spawnedAuxiliaryIds: MutableList<EmployeeId>,
        readySingletons: MutableList<ContainerDriver>,
    ) {
        for ((driver, plan) in plans) {
            when (plan) {
                is DriverPlan.SharedSingleton -> {
                    val factory = factories.find(plan.type)
                    if (factory == null) {
                        if (plan.optional) continue
                        error("Employee type ${plan.type.value} unavailable")
                    }
                    val spawned = supervisorHost.ensureSingleton(factory.type)
                    driver.onSingletonReady(spawned.endpoint, containerId)
                    readySingletons.add(driver)
                }

                is DriverPlan.PerContainer -> {
                    val factory = factories.get(plan.request.type)
                    val spawned = supervisorHost.spawn(plan.request.copy(type = factory.type))
                    spawnedAuxiliaryIds.add(spawned.id)
                    children.retainAuxiliary(spawned.employee)
                }
            }
        }
    }

    suspend fun rollbackDrivers(
        containerId: String,
        supervisorHost: EmployeeHost,
        spawnedAuxiliaryIds: List<EmployeeId>,
        readySingletons: List<ContainerDriver>,
    ) {
        withContext(NonCancellable) {
            for (driver in readySingletons.asReversed()) {
                try {
                    driver.onContainerStopped(
                        containerId,
                        supervisorHost::peekSingleton,
                    )
                } catch (e: CancellationException) {
                    throw e
                } catch (error: Throwable) {
                    Log.w(TAG, "Rollback onContainerStopped failed for $containerId", error)
                }
            }
            for (id in spawnedAuxiliaryIds.asReversed()) {
                try {
                    supervisorHost.stop(id)
                } catch (e: CancellationException) {
                    throw e
                } catch (error: Throwable) {
                    Log.w(TAG, "Rollback stop failed for auxiliary $id", error)
                }
            }
        }
    }

    private companion object {
        const val TAG = "AslSentry"
    }
}

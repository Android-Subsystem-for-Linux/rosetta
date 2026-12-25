package com.github.asl.sys.sentry

import android.content.Context
import android.content.Intent
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.process.EmployeeManager
import com.github.asl.process.ServiceBinding
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** The sentry holds its executor address spaces and optional auxiliary child employees (e.g. graphics). */
class SentryChildBindings(private val context: Context, parentScope: CoroutineScope) {
    private class BoundChild(val employee: EmployeeRef, val connection: ServiceBinding)

    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
    )
    private val mutex = Mutex()
    private val executors = mutableMapOf<EmployeeId, BoundChild>()
    private val auxiliary = mutableMapOf<EmployeeId, BoundChild>()
    private var closed = false

    suspend fun retainExecutor(employee: EmployeeRef) = retain(executors, employee)

    /** Retains a non-executor child Employee (such as GraphicsRole) until Sentry closes or it dies. */
    suspend fun retainAuxiliary(employee: EmployeeRef) = retain(auxiliary, employee)

    private suspend fun retain(target: MutableMap<EmployeeId, BoundChild>, employee: EmployeeRef) {
        val intent = Intent().setClassName(context, employee.component)
            .putExtra(EmployeeManager.EXTRA_LAUNCH, employee.launch)
        val binding = ServiceBinding(
            context,
            intent,
            Context.BIND_IMPORTANT or Context.BIND_AUTO_CREATE,
            employee.id,
            { dead ->
                mutex.withLock {
                    if (target[employee.id]?.connection === dead) {
                        target.remove(employee.id)
                    } else {
                        null
                    }
                }?.connection?.close()
            },
            scope,
        )
        val candidate = BoundChild(employee, binding)
        val child = mutex.withLock {
            check(!closed)
            target.getOrPut(employee.id) { candidate }
        }
        if (child !== candidate) {
            binding.close()
            check(child.employee.binder == employee.binder)
            child.connection.awaitConnected()
            return
        }
        var retained = false
        try {
            check(BinderRpc.binderOf(binding.connect()) == employee.binder)
            mutex.withLock {
                check(!closed && target[employee.id] === child && employee.binder.isBinderAlive)
            }
            retained = true
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    mutex.withLock { if (target[employee.id] === child) target.remove(employee.id) }
                    binding.close()
                }
            }
        }
    }

    /** The live children other than retiring executors, for adoption by a new Boss. */
    suspend fun adoptable(retiring: Set<String>): List<EmployeeRef> = mutex.withLock {
        val liveExecutors = executors.values
            .filter { it.employee.binder.isBinderAlive && it.employee.id.value !in retiring }
            .map { it.employee }
        val liveAuxiliary = auxiliary.values
            .filter { it.employee.binder.isBinderAlive }
            .map { it.employee }
        liveExecutors + liveAuxiliary
    }

    suspend fun awaitExecutorDeath(employee: EmployeeRef) {
        val child = mutex.withLock { executors[employee.id] }
        if (child == null) {
            check(!employee.binder.isBinderAlive) { "Executor death has not been established" }
            return
        }
        check(child.employee.binder == employee.binder) { "Executor birth changed" }
        // The death callback owns removal/unbinding. Keep importance and the
        // original death observer until the process has actually exited.
        child.connection.awaitDeath()
    }

    suspend fun close() {
        val bindings = mutex.withLock {
            closed = true
            executors.values.map { it.connection } + auxiliary.values.map { it.connection }
        }
        try {
            bindings.forEach { binding ->
                runCatching { binding.stop() }
                    .onFailure { error -> Log.w(TAG, "Failed to stop child binding", error) }
            }
            bindings.forEach { binding ->
                runCatching { binding.awaitDeath() }
                    .onFailure { error ->
                        if (error is CancellationException) {
                            currentCoroutineContext().ensureActive()
                        }
                        Log.w(TAG, "Timed out waiting for child binding death", error)
                    }
            }
        } finally {
            withContext(NonCancellable) {
                scope.coroutineContext.job.cancelAndJoin()
            }
        }
    }

    private companion object {
        const val TAG = "SentryChildBindings"
    }
}

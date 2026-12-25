package com.github.asl.process

import com.github.asl.parcel.process.EmptyArgument

/**
 * Base [EmployeeService] for single-session hosted services whose session opens asynchronously in
 * [onStartEmployee], gates endpoint calls via [awaitSession], reports idleness from the active
 * session, and tears down deterministically in [onClose] even when closing races with startup.
 */
abstract class ManagedSessionService : EmployeeService<EmptyArgument>() {
    /** Active runtime session owned by a [ManagedSessionService]. */
    interface Session {
        val isIdle: Boolean get() = false

        suspend fun close()
    }

    private val gate by lazy {
        ManagedSessionGate(
            logTag = logTag,
            ownerName = javaClass.simpleName,
            onOpened = ::notifyIdleStateChanged,
        )
    }

    override val retainSelf: Boolean get() = true

    protected open val logTag: String get() = javaClass.simpleName

    protected abstract suspend fun openSession(): Session

    protected suspend fun awaitSession(): Session = gate.await()

    final override suspend fun onStartEmployee() = gate.open(::openSession)

    final override val isIdle: Boolean get() = gate.isIdle

    final override suspend fun onClose() = gate.close()
}

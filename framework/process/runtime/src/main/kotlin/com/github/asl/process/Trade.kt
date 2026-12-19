package com.github.asl.process

import android.content.Context
import android.os.Parcelable
import com.github.asl.parcel.process.EmployeeRef
import kotlinx.coroutines.CoroutineScope

abstract class Trade<Arguments : Parcelable, Endpoint : Any>(
    protected val arguments: Arguments,
    protected val environment: EmployeeEnvironment,
) {
    protected val context: Context get() = environment.context
    protected val applicationContext: Context get() = context.applicationContext
    protected val scope: CoroutineScope get() = environment.scope

    /** Whether the Employee retains its own Service binding so it can outlive a Boss restart. */
    open val retainSelf: Boolean get() = false

    /**
     * Whether this Trade currently has no active client sessions and is eligible for automatic
     * idle reclamation or pressure [trim] under [TradeLaunchPolicy.SharedSingleton].
     */
    open val isIdle: Boolean get() = false

    abstract val endpoint: Endpoint

    open suspend fun bound() {}

    /** Boss's object for this Employee, delivered after creation and after each restart. */
    open suspend fun attachHost(host: EmployeeHost) {}

    /** The child Employees this Employee binds itself, for adoption by a restarted Boss. */
    open suspend fun children(): List<EmployeeRef> = emptyList()

    /** Releases children that can be recreated when Employee components run out. */
    open suspend fun trim() {}

    abstract suspend fun close()
}

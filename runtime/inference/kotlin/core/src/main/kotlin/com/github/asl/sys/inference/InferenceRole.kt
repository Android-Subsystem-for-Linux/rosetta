// Licensed under GNU AGPL-3.0 with the Hardware Acceleration Runtime Linking Exception;
// see LICENSE and LICENSE-EXCEPTION in the repository root.

package com.github.asl.sys.inference

import android.os.IBinder
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.RoleKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ManagedSessionRole
import com.github.asl.process.RoleFactory
import com.github.asl.process.SingletonRoleFactory
import com.google.auto.service.AutoService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Shared top-level inference service hosting KServe v2 / Triton gRPC endpoints per container.
 * Uses `idleTimeout = null` and overrides [isIdle] via [InferenceSession.isIdle] (`boundContainers`
 * empty) so Android memory trims never terminate active container listeners while still reclaiming
 * idle native allocator pages.
 */
class InferenceRole(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    ManagedSessionRole<EmptyArgument, InferenceControl>(arguments, environment) {
    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : SingletonRoleFactory<InferenceControl>(KEY, idleTimeout = null) {
        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            InferenceRole(arguments, environment)

        override fun asBinder(endpoint: InferenceControl, scope: CoroutineScope): IBinder =
            InferenceControlBinder.asBinder(endpoint, scope)
    }

    @Volatile
    private var activeSession: InferenceSession? = null

    override val logTag: String get() = TAG

    override val endpoint: InferenceControl = object : InferenceControl {
        override suspend fun caps(): String = awaitInferenceSession().caps()

        override suspend fun bindContainer(containerId: String) {
            awaitInferenceSession().bindContainer(containerId)
        }

        override suspend fun unbindContainer(containerId: String) {
            awaitInferenceSession().unbindContainer(containerId)
        }
    }

    override suspend fun openSession(): Session =
        InferenceSession.open(applicationContext).also { activeSession = it }

    override suspend fun trim() {
        val current = activeSession ?: return
        withContext(Dispatchers.IO) {
            current.trim()
        }
    }

    private suspend fun awaitInferenceSession(): InferenceSession =
        awaitSession() as InferenceSession

    companion object {
        private const val TAG = "AslInference"
        val KEY: RoleKey = RoleKey("inference")
    }
}

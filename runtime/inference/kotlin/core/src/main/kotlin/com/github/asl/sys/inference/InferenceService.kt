// Licensed under GNU AGPL-3.0 with the Hardware Acceleration Runtime Linking Exception;
// see LICENSE and LICENSE-EXCEPTION in the repository root.

package com.github.asl.sys.inference

import android.os.IBinder
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.ManagedSessionService
import com.github.asl.process.SingletonEmployeeFactory
import com.google.auto.service.AutoService
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Shared top-level inference service hosting KServe v2 / Triton gRPC endpoints per container.
 * Uses `idleTimeout = null` and overrides [isIdle] via [InferenceSession.isIdle] (`boundContainers`
 * empty) so Android memory trims never terminate active container listeners while still reclaiming
 * idle native allocator pages.
 */
class InferenceService : ManagedSessionService() {
    @AutoService(EmployeeFactory::class)
    class Factory : SingletonEmployeeFactory(TYPE, serviceFactory = ::InferenceService)

    @Volatile
    private var activeSession: InferenceSession? = null

    override val logTag: String get() = TAG

    override fun createEndpointBinder(): IBinder = InferenceControlBinder.asBinder(
        object : InferenceControl {
            override suspend fun bindContainer(containerId: String) {
                awaitInferenceSession().bindContainer(containerId)
            }

            override suspend fun unbindContainer(containerId: String) {
                awaitInferenceSession().unbindContainer(containerId)
            }
        },
        scope,
    )

    override suspend fun openSession(): Session =
        InferenceSession.open(applicationContext).also { activeSession = it }

    override suspend fun onTrim() {
        val current = activeSession ?: return
        withContext(Dispatchers.IO) {
            current.trim()
        }
    }

    private suspend fun awaitInferenceSession(): InferenceSession =
        awaitSession() as InferenceSession

    companion object {
        private const val TAG = "AslInference"
        val TYPE: EmployeeType = EmployeeType("inference")
    }
}

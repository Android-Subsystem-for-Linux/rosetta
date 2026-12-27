package com.github.asl.sys.tpm

import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.EmployeeService
import com.github.asl.sys.tpm.bindings.NativeTpmSession
import com.google.auto.service.AutoService
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive

/**
 * Per-container host software TPM 2.0 Employee backed by `libtpms` (`libasl.tpm.so`) and
 * hardware-backed AndroidKeyStore AES-256-GCM persistent state encryption.
 *
 * Each container runs in its own isolated Employee process because `libtpms` holds TPM 2.0 state
 * in process-global C statics.
 */
class TpmService : EmployeeService<TpmArguments>() {
    @AutoService(EmployeeFactory::class)
    class Factory :
        EmployeeFactory<TpmArguments>(
            type = TYPE,
            argumentsType = TpmArguments::class.java,
            argumentsSerializer = TpmArguments.serializer(),
            serviceFactory = ::TpmService,
        )

    private val socketFile by lazy {
        TpmPaths.socketFile(applicationContext, arguments.containerId)
    }
    private val closing = AtomicBoolean(false)

    @Volatile private var nativeSession: NativeTpmSession? = null

    // Keeps the container's TPM employee alive across Supervisor restarts while SentryService
    // owns it.
    override val retainSelf: Boolean = true

    override suspend fun onStartEmployee() {
        val target = TpmPaths.persistentTarget(applicationContext.dataDir, arguments)
        val store = EncryptedTpmStateStore(target)
        store.prepareKeys()
        val opened = NativeTpmSession.open(socketFile.absolutePath, store)
        try {
            currentCoroutineContext().ensureActive()
            check(!closing.get()) { "TPM session closing for ${arguments.containerId}" }
            nativeSession = opened
        } catch (error: Throwable) {
            opened.shutdown()
            opened.close()
            throw error
        }
    }

    override suspend fun onClose() {
        closing.set(true)
        val session = nativeSession
        nativeSession = null
        session?.shutdown()
        session?.close()
    }

    companion object {
        val TYPE = EmployeeType("tpm")
    }
}

package com.github.asl.sys.tpm

import android.os.IBinder
import com.github.asl.parcel.process.TradeKey
import com.github.asl.parcel.tpm.TpmArguments
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.google.auto.service.AutoService
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive

/**
 * Per-container host software TPM 2.0 Employee backed by `libtpms` (`libasl.tpm.so`) and
 * hardware-backed AndroidKeyStore AES-256-GCM persistent state encryption.
 *
 * Each container runs in its own isolated Employee process because `libtpms` holds TPM 2.0 state
 * in process-global C statics.
 */
class TpmTrade(arguments: TpmArguments, environment: EmployeeEnvironment) :
    Trade<TpmArguments, TpmControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<TpmArguments, TpmControl> {
        override val key = KEY
        override val argumentsType = TpmArguments::class.java
        override val argumentsSerializer = TpmArguments.serializer()

        override fun create(arguments: TpmArguments, environment: EmployeeEnvironment) =
            TpmTrade(arguments, environment)

        override fun asClient(binder: IBinder): TpmControl = TpmControlBinder.asClient(binder)

        override fun asBinder(endpoint: TpmControl, scope: CoroutineScope): IBinder =
            TpmControlBinder.asBinder(endpoint)
    }

    private val socketFile by lazy {
        TpmPaths.socketFile(applicationContext, arguments.containerId)
    }
    private val closing = AtomicBoolean(false)

    @Volatile private var nativeSession: NativeTpmSession? = null

    // Keeps the container's TPM employee alive across Boss restarts while SentryTrade owns it.
    override val retainSelf: Boolean = true

    override val endpoint: TpmControl = object : TpmControl {
        override fun socketPath(): String {
            check(nativeSession != null) { "TPM session unavailable for ${arguments.containerId}" }
            return socketFile.absolutePath
        }
    }

    override suspend fun bound() {
        val target = TpmPaths.persistentTarget(applicationContext.dataDir, arguments)
        val store = EncryptedTpmStateStore(target)
        store.prepareKeys()
        socketFile.parentFile?.mkdirs()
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

    override suspend fun close() {
        closing.set(true)
        val session = nativeSession
        nativeSession = null
        session?.shutdown()
        session?.close()
    }

    companion object {
        val KEY = TradeKey("tpm")
    }
}

package com.github.asl.sys.bluetooth

import android.content.Context
import android.os.IBinder
import android.util.Log
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.process.TradeLaunchPolicy
import com.github.asl.sys.bluetooth.bindings.BluetoothException
import com.github.asl.sys.bluetooth.bindings.BluetoothHost
import com.github.asl.sys.bluetooth.bindings.NativeAdvertisingParams
import com.github.asl.sys.bluetooth.bindings.NativeBluetoothSession
import com.github.asl.sys.bluetooth.bindings.NativeGattDatabase
import com.github.asl.sys.bluetooth.bindings.NativeGattReadResult
import com.github.asl.sys.bluetooth.bindings.NativeGattSessionInfo
import com.github.asl.sys.bluetooth.bindings.NativeStreamHandle
import com.github.asl.sys.bluetooth.bindings.NativeStreamReady
import com.google.auto.service.AutoService
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CompletableJob
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * On-demand shared top-level Bluetooth bridge for containers declaring `dev.asl.bluetooth=true`.
 * Exposes a single P2P D-Bus (`dev.asl.Bluetooth1`) + `SCM_RIGHTS` `SOCK_SEQPACKET` endpoint at
 * `<dataDir>/run/bluetooth/bt.sock` driven by `libasl.bluetooth.so` + LGPL-2.1+
 * `libbluez_shared.so` and backed exclusively by public Android Bluetooth SDK APIs. Automatically
 * reclaimed after 60s idle once all container sessions close.
 */
class BluetoothTrade(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    Trade<EmptyArgument, BluetoothControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<EmptyArgument, BluetoothControl> {
        override val key = KEY
        override val argumentsType = EmptyArgument::class.java
        override val argumentsSerializer = EmptyArgument.serializer()
        override val launchPolicy =
            TradeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = IDLE_TIMEOUT)

        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            BluetoothTrade(arguments, environment)

        override fun asClient(binder: IBinder): BluetoothControl =
            BluetoothControlBinder.asClient(binder)

        override fun asBinder(endpoint: BluetoothControl, scope: CoroutineScope): IBinder =
            BluetoothControlBinder.asBinder(endpoint, scope)
    }

    /**
     * Direct UniFFI [BluetoothHost] implementation delegating Rust host callbacks straight to
     * Android Bluetooth managers without an intermediate command bus.
     */
    internal class HostBridge(
        private val scope: CoroutineScope,
        private val createBondFn: (String) -> Boolean,
        private val fetchUuidsFn: suspend (String) -> List<String>,
        private val scanArbiter: ScanArbiter,
        private val gattClient: GattClientManager? = null,
        private val bleAdvertising: BleAdvertisingManager? = null,
        private val gattPeripheral: GattPeripheralManager? = null,
        private val streamBridge: SocketStreamBridge? = null,
        private val onActiveSessionsChangedFn: (UInt) -> Unit = {},
        private val onIncomingStreamFn: (
            listenerId: ULong,
            incomingId: ULong,
            peerAddress: String,
            peerAddrType: UByte,
            mtu: UInt,
        ) -> Unit = { _, _, _, _, _ -> },
        private val onSessionClosedFn: (String) -> Unit = {},
    ) : BluetoothHost {
        override fun onActiveSessionsChanged(count: UInt) = onActiveSessionsChangedFn(count)

        override suspend fun setDiscovery(
            sessionId: String,
            enabled: Boolean,
            transportMask: UInt,
        ) = runHostCall("setDiscovery") {
            if (!scanArbiter.setDiscovery(sessionId, enabled, transportMask.toInt())) {
                throw BluetoothException.Failed("Discovery start rejected or rate-limited")
            }
        }

        override suspend fun createBond(sessionId: String, address: String, addressType: UByte) =
            runHostCall("createBond") {
                if (!createBondFn(address)) {
                    throw BluetoothException.Failed("createBond rejected for $address")
                }
            }

        override suspend fun fetchUuids(
            sessionId: String,
            address: String,
            addressType: UByte,
        ): List<String> = runHostCall("fetchUuids") { fetchUuidsFn(address) }

        override suspend fun gattConnect(
            sessionId: String,
            address: String,
            addressType: UByte,
        ): NativeGattSessionInfo = runHostCall("gattConnect") {
            val mgr = gattClient ?: throw BluetoothException.Failed("GATT client unavailable")
            mgr.connect(sessionId, address)
        }

        override fun gattDisconnect(sessionId: String, connId: String) {
            val mgr = gattClient ?: return
            scope.launch(Dispatchers.IO) { mgr.disconnect(sessionId, connId) }
        }

        override suspend fun gattRead(
            sessionId: String,
            connId: String,
            handle: UInt,
        ): NativeGattReadResult = try {
            val res = gattClient?.read(sessionId, connId, handle.toInt())
                ?: GattClientManager.ReadResult(GattClientManager.ATT_ERR_UNLIKELY, ByteArray(0))
            NativeGattReadResult(res.attStatus.toUInt(), res.value)
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (err: Exception) {
            Log.w(TAG, "BluetoothHost.gattRead failed for $connId", err)
            NativeGattReadResult(GattClientManager.ATT_ERR_UNLIKELY.toUInt(), ByteArray(0))
        }

        override suspend fun gattWrite(
            sessionId: String,
            connId: String,
            handle: UInt,
            value: ByteArray,
            withoutResponse: Boolean,
        ): UInt = try {
            val status =
                gattClient?.write(sessionId, connId, handle.toInt(), value, withoutResponse)
                    ?: GattClientManager.ATT_ERR_UNLIKELY
            status.toUInt()
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (err: Exception) {
            Log.w(TAG, "BluetoothHost.gattWrite failed for $connId", err)
            GattClientManager.ATT_ERR_UNLIKELY.toUInt()
        }

        override suspend fun gattSetNotify(
            sessionId: String,
            connId: String,
            valueHandle: UInt,
            notify: Boolean,
            indicate: Boolean,
        ): UInt = try {
            val status =
                gattClient?.setNotify(sessionId, connId, valueHandle.toInt(), notify, indicate)
                    ?: GattClientManager.ATT_ERR_UNLIKELY
            status.toUInt()
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (err: Exception) {
            Log.w(TAG, "BluetoothHost.gattSetNotify failed for $connId", err)
            GattClientManager.ATT_ERR_UNLIKELY.toUInt()
        }

        override suspend fun setAdvertising(sessionId: String, params: NativeAdvertisingParams) =
            runHostCall("setAdvertising") {
                val mgr = bleAdvertising
                    ?: throw BluetoothException.Failed("BLE advertising unavailable")
                if (!mgr.setAdvertising(sessionId, params)) {
                    throw BluetoothException.Failed("BLE advertising rejected")
                }
            }

        override suspend fun syncGattServer(sessionId: String, database: NativeGattDatabase) =
            runHostCall("syncGattServer") {
                val mgr = gattPeripheral
                    ?: throw BluetoothException.Failed("GATT peripheral unavailable")
                mgr.syncGattServer(sessionId, database)
            }

        override fun gattServerReply(
            sessionId: String,
            requestId: UInt,
            attStatus: UInt,
            value: ByteArray,
        ) {
            gattPeripheral?.handleReply(sessionId, requestId.toInt(), attStatus.toInt(), value)
        }

        override fun gattServerNotify(
            sessionId: String,
            remoteAddress: String,
            valueHandle: UInt,
            value: ByteArray,
            indication: Boolean,
        ) {
            gattPeripheral?.handleNotify(
                sessionId,
                remoteAddress,
                valueHandle.toInt(),
                value,
                indication,
            )
        }

        override suspend fun openStream(
            sessionId: String,
            transport: UByte,
            address: String,
            uuid: String,
            psm: UInt,
            secure: Boolean,
            stream: NativeStreamHandle,
        ): NativeStreamReady = runHostCall("openStream") {
            val bridge = streamBridge
                ?: throw BluetoothException.Failed("Stream bridge unavailable")
            bridge.openStream(sessionId, transport, address, uuid, psm, secure, stream, scope)
        }

        override suspend fun listenStream(
            sessionId: String,
            listenerId: ULong,
            transport: UByte,
            uuid: String,
            serviceName: String,
            secure: Boolean,
        ): UInt = runHostCall("listenStream") {
            val bridge = streamBridge
                ?: throw BluetoothException.Failed("Stream bridge unavailable")
            bridge.listenStream(
                sessionId = sessionId,
                listenerId = listenerId,
                transport = transport,
                uuid = uuid,
                serviceName = serviceName,
                secure = secure,
                scope = scope,
                onIncoming = onIncomingStreamFn,
            )
        }

        override fun closeListener(sessionId: String, listenerId: ULong) {
            streamBridge?.closeListener(listenerId)
        }

        override suspend fun acceptStream(
            sessionId: String,
            incomingId: ULong,
            stream: NativeStreamHandle,
        ) = runHostCall("acceptStream") {
            val bridge = streamBridge
                ?: throw BluetoothException.Failed("Stream bridge unavailable")
            bridge.acceptStream(sessionId, incomingId, stream, scope)
        }

        override fun releaseSession(sessionId: String) {
            scanArbiter.releaseSession(sessionId)
            gattClient?.releaseSession(sessionId)
            bleAdvertising?.releaseSession(sessionId)
            gattPeripheral?.releaseSession(sessionId)
            streamBridge?.releaseSession(sessionId)
            onSessionClosedFn(sessionId)
        }

        private inline fun <T> runHostCall(op: String, block: () -> T): T = try {
            block()
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (err: BluetoothException) {
            throw err
        } catch (err: Exception) {
            Log.w(TAG, "BluetoothHost.$op failed", err)
            val failure = BluetoothException.Failed(err.message ?: err.javaClass.simpleName)
            failure.initCause(err)
            throw failure
        }
    }

    private class RunningHost(
        val session: NativeBluetoothSession,
        val monitor: AdapterMonitor,
        private val hostJob: CompletableJob,
        private val scanArbiter: ScanArbiter,
        private val gattClient: GattClientManager,
        private val bleAdvertising: BleAdvertisingManager,
        private val gattPeripheral: GattPeripheralManager,
        private val streamBridge: SocketStreamBridge,
        private val sockFile: File,
        private val idleFlag: AtomicBoolean,
    ) {
        val isIdle: Boolean
            get() = idleFlag.get()

        suspend fun close() {
            // Drop Arc<dyn BluetoothHost> inside Rust first to break the Kotlin <-> Rust cycle.
            runCatching { session.shutdown() }.onFailure {}
            runCatching { session.close() }.onFailure {}
            hostJob.cancel()
            monitor.close()
            scanArbiter.close()
            gattClient.close()
            bleAdvertising.close()
            gattPeripheral.close()
            streamBridge.close()
            withContext(Dispatchers.IO) { runCatching { sockFile.delete() }.onFailure {} }
        }
    }

    private val ready = CompletableDeferred<RunningHost>()

    // Keeps the shared Bluetooth bridge alive across Boss restarts.
    override val retainSelf: Boolean = true

    override val endpoint: BluetoothControl = object : BluetoothControl {
        override suspend fun socketPath(): String {
            ready.await()
            return socketFile(applicationContext).absolutePath
        }

        override suspend fun refreshAdapter() {
            ready.await().monitor.emitAdapterSnapshot()
        }
    }

    override suspend fun bound() {
        val started = try {
            startHost()
        } catch (error: Throwable) {
            Log.e(TAG, "Failed to start BluetoothTrade native server", error)
            ready.completeExceptionally(error)
            throw error
        }
        if (ready.complete(started)) {
            environment.notifyIdleStateChanged()
        } else {
            withContext(NonCancellable) { started.close() }
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    override val isIdle: Boolean
        get() = ready.isCompleted &&
            ready.getCompletionExceptionOrNull() == null &&
            ready.getCompleted().isIdle

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() = withContext(NonCancellable) {
        ready.cancel()
        if (ready.isCompleted && ready.getCompletionExceptionOrNull() == null) {
            ready.getCompleted().close()
        }
    }

    private suspend fun startHost(): RunningHost {
        val dir = socketDirectory(applicationContext)
        val sock = socketFile(applicationContext)
        withContext(Dispatchers.IO) {
            check(dir.isDirectory || dir.mkdirs()) {
                "Failed to create Bluetooth socket directory ${dir.absolutePath}"
            }
            if (sock.exists()) {
                check(sock.delete()) {
                    "Failed to remove stale Bluetooth socket ${sock.absolutePath}"
                }
            }
        }

        val hostJob = SupervisorJob(environment.scope.coroutineContext[Job])
        val scope = CoroutineScope(hostJob + Dispatchers.IO)
        var sessionRef: NativeBluetoothSession? = null
        val idleFlag = AtomicBoolean(true)

        val monitor = AdapterMonitor(
            context = applicationContext,
            onAdapterChanged = { info -> sessionRef?.pushAdapterChanged(info) },
            onDeviceFound = { dev -> sessionRef?.pushDeviceFound("", dev) },
            onBondChanged = { addr, addrType, bonded ->
                sessionRef?.pushBondChanged(addr, addrType, bonded)
            },
        )
        val scanArbiter = ScanArbiter(
            driver = ScanArbiter.AndroidDriver(applicationContext) { monitor.adapter },
            onDeviceFound = { sid, dev -> sessionRef?.pushDeviceFound(sid, dev) },
            onDiscoveryChanged = { active, mask ->
                sessionRef?.pushDiscoveryChanged("", active, mask.toUInt())
            },
        )
        val gattClient = GattClientManager(
            context = applicationContext,
            adapterProvider = { monitor.adapter },
            onNotification = { sid, connId, handle, data, indication ->
                sessionRef?.pushGattNotification(sid, connId, handle.toUInt(), data, indication)
            },
            onDisconnected = { sid, connId, reason ->
                sessionRef?.pushGattDisconnected(sid, connId, reason.toUInt())
            },
        )
        val bleAdvertising = BleAdvertisingManager(applicationContext) { monitor.adapter }
        val gattPeripheral = GattPeripheralManager(
            context = applicationContext,
            managerProvider = { monitor.manager },
            onCentralConnection = { sid, addr, addrType, connected ->
                sessionRef?.pushPeripheralConnection(sid, addr, addrType, connected)
            },
            onServerRequest = { sid, req ->
                sessionRef?.pushGattServerRequest(sid, req)
            },
        )
        val streamBridge = SocketStreamBridge(applicationContext) { monitor.adapter }

        val hostBridge = HostBridge(
            scope = scope,
            createBondFn = monitor::createBond,
            fetchUuidsFn = monitor::fetchUuids,
            scanArbiter = scanArbiter,
            gattClient = gattClient,
            bleAdvertising = bleAdvertising,
            gattPeripheral = gattPeripheral,
            streamBridge = streamBridge,
            onActiveSessionsChangedFn = { count ->
                idleFlag.set(count == 0u)
                environment.notifyIdleStateChanged()
            },
            onIncomingStreamFn = { listenerId, incomingId, peerAddress, peerAddrType, mtu ->
                sessionRef?.pushIncomingStream(
                    listenerId = listenerId,
                    incomingId = incomingId,
                    peerAddress = peerAddress,
                    peerAddrType = peerAddrType,
                    mtu = mtu,
                )
            },
        )
        val session = NativeBluetoothSession.open(
            socketPath = sock.absolutePath,
            initialAdapter = monitor.snapshot(),
            host = hostBridge,
        )
        sessionRef = session
        monitor.start()

        return RunningHost(
            session = session,
            monitor = monitor,
            hostJob = hostJob,
            scanArbiter = scanArbiter,
            gattClient = gattClient,
            bleAdvertising = bleAdvertising,
            gattPeripheral = gattPeripheral,
            streamBridge = streamBridge,
            sockFile = sock,
            idleFlag = idleFlag,
        )
    }

    companion object {
        internal const val TAG = "AslBluetooth"
        val KEY = TradeKey("bluetooth")
        private val IDLE_TIMEOUT = 60.seconds

        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/bluetooth")

        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "bt.sock")
    }
}

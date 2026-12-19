package com.github.asl.sys.bluetooth

import android.content.Context
import android.os.IBinder
import android.util.Log
import com.github.asl.foundation.UnixAddress
import com.github.asl.foundation.UnixServerSocketFactory
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.process.TradeLaunchPolicy
import com.google.auto.service.AutoService
import io.grpc.InsecureServerCredentials
import io.grpc.Server
import io.grpc.okhttp.OkHttpServerBuilder
import java.io.File
import java.util.concurrent.TimeUnit
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.withContext

/**
 * On-demand shared top-level Bluetooth bridge for containers declaring `dev.asl.bluetooth=true`.
 * Exposes a single gRPC-over-UDS endpoint at `<dataDir>/run/bluetooth/bt.sock` backed exclusively
 * by public Android Bluetooth SDK APIs so Sentry processes never touch Android Bluetooth binders.
 * Automatically reclaimed after 60s idle via [TradeLaunchPolicy.SharedSingleton] once all active
 * container sessions close.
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

    private class RunningServer(
        val sockFile: File,
        val server: Server,
        val service: BluetoothGrpcService,
        val monitor: AdapterMonitor,
        val scanArbiter: ScanArbiter,
        val gattClient: GattClientManager,
        val bleAdvertising: BleAdvertisingManager,
        val gattPeripheral: GattPeripheralManager,
        val streamBridge: SocketStreamBridge,
    ) {
        fun close() {
            runCatching { server.shutdownNow() }.onFailure {}
            runCatching { server.awaitTermination(2, TimeUnit.SECONDS) }.onFailure {}
            runCatching { sockFile.delete() }.onFailure {}
            runCatching { streamBridge.close() }.onFailure {}
            runCatching { gattPeripheral.close() }.onFailure {}
            runCatching { bleAdvertising.close() }.onFailure {}
            runCatching { gattClient.close() }.onFailure {}
            runCatching { scanArbiter.close() }.onFailure {}
            runCatching { monitor.close() }.onFailure {}
        }
    }

    private val ready = CompletableDeferred<RunningServer>()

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
            withContext(Dispatchers.IO) { startServer() }
        } catch (error: Throwable) {
            Log.e(TAG, "Failed to start BluetoothTrade gRPC server", error)
            ready.completeExceptionally(error)
            throw error
        }
        if (ready.complete(started)) {
            environment.notifyIdleStateChanged()
        } else {
            withContext(NonCancellable + Dispatchers.IO) { started.close() }
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    override val isIdle: Boolean
        get() = ready.isCompleted &&
            ready.getCompletionExceptionOrNull() == null &&
            ready.getCompleted().service.activeSessionCount() == 0

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() = withContext(NonCancellable) {
        ready.cancel()
        if (ready.isCompleted && ready.getCompletionExceptionOrNull() == null) {
            withContext(Dispatchers.IO) { ready.getCompleted().close() }
        }
    }

    private fun startServer(): RunningServer {
        val dir = socketDirectory(applicationContext)
        check(dir.isDirectory || dir.mkdirs()) {
            "Failed to create Bluetooth socket directory ${dir.absolutePath}"
        }
        val sock = socketFile(applicationContext)
        if (sock.exists()) {
            check(sock.delete()) { "Failed to remove stale Bluetooth socket ${sock.absolutePath}" }
        }

        var service: BluetoothGrpcService? = null
        val monitor = AdapterMonitor(applicationContext) { ev -> service?.broadcastEvent(ev) }
        val scanArbiter = ScanArbiter(
            driver = ScanArbiter.AndroidDriver(applicationContext) { monitor.adapter },
            onBroadcastEvent = { ev -> service?.broadcastEvent(ev) },
            onSessionEvent = { sid, ev -> service?.sendToSession(sid, ev) },
        )
        val gattClient = GattClientManager(
            context = applicationContext,
            adapterProvider = { monitor.adapter },
            onSessionEvent = { sid, ev -> service?.sendToSession(sid, ev) },
        )
        val bleAdvertising = BleAdvertisingManager(applicationContext) { monitor.adapter }
        val gattPeripheral = GattPeripheralManager(
            context = applicationContext,
            managerProvider = { monitor.manager },
            onSessionEvent = { sid, ev -> service?.sendToSession(sid, ev) },
        )
        val streamBridge = SocketStreamBridge(applicationContext) { monitor.adapter }

        val grpcService = BluetoothGrpcService(
            adapterSnapshot = monitor::snapshot,
            createBondFn = monitor::createBond,
            fetchUuidsFn = monitor::fetchUuids,
            scanArbiter = scanArbiter,
            gattClient = gattClient,
            bleAdvertising = bleAdvertising,
            gattPeripheral = gattPeripheral,
            streamBridge = streamBridge,
            onIdleStateChanged = environment::notifyIdleStateChanged,
        )
        service = grpcService
        monitor.start()

        val ioExecutor = Dispatchers.IO.asExecutor()
        val server = OkHttpServerBuilder
            .forPort(UnixAddress.ofFile(sock), InsecureServerCredentials.create())
            .socketFactory(UnixServerSocketFactory())
            .executor(ioExecutor)
            .transportExecutor(ioExecutor)
            .addService(grpcService)
            .build()
            .start()
        return RunningServer(
            sock,
            server,
            grpcService,
            monitor,
            scanArbiter,
            gattClient,
            bleAdvertising,
            gattPeripheral,
            streamBridge,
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

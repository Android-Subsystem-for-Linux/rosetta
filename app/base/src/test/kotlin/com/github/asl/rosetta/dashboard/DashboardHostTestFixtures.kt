package com.github.asl.rosetta.dashboard

import android.os.DeadObjectException
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import android.webkit.CookieManager
import android.webkit.ValueCallback
import android.webkit.WebView
import androidx.compose.ui.unit.IntSize
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import com.github.asl.binder.BinderProxy
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.process.Supervisor
import com.github.asl.rosetta.webui.WebUiClient
import com.github.asl.rosetta.webui.WebUiControl
import com.github.asl.startup.FailurePolicy
import com.github.asl.startup.Processes
import com.github.asl.startup.StartupEngine
import com.github.asl.startup.Triggers
import com.github.asl.startup.task.TaskCompute
import com.github.asl.startup.task.TaskRegistration
import com.github.asl.sys.engine.EngineControl
import java.io.FileDescriptor
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first

internal class FakeBinder(@Volatile var alive: Boolean = true) : IBinder {
    private val recipients = mutableListOf<IBinder.DeathRecipient>()

    fun die() {
        alive = false
        val snapshot = recipients.toList()
        recipients.clear()
        snapshot.forEach { it.binderDied() }
    }

    override fun getInterfaceDescriptor(): String = "fake"

    override fun pingBinder(): Boolean = alive

    override fun isBinderAlive(): Boolean = alive

    override fun queryLocalInterface(descriptor: String): IInterface? = null

    override fun dump(fd: FileDescriptor, args: Array<out String>?) = Unit

    override fun dumpAsync(fd: FileDescriptor, args: Array<out String>?) = Unit

    override fun transact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean = false

    override fun linkToDeath(recipient: IBinder.DeathRecipient, flags: Int) {
        if (!alive) throw DeadObjectException()
        recipients += recipient
    }

    override fun unlinkToDeath(recipient: IBinder.DeathRecipient, flags: Int): Boolean =
        recipients.remove(recipient)
}

internal class FakeSupervisor(override val binder: FakeBinder = FakeBinder()) :
    Supervisor,
    BinderProxy {
    override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee =
        throw UnsupportedOperationException()

    override suspend fun find(name: String): NamedEmployee? = null

    override suspend fun listEmployees(): List<EmployeeInfo> = emptyList()

    override suspend fun stopEmployee(id: EmployeeId) = Unit
}

internal class FakeEngineControl(override val binder: FakeBinder = FakeBinder()) :
    EngineControl,
    BinderProxy {
    override suspend fun socketPath(): String = "/tmp/docker.sock"

    override suspend fun readConfig(): String = "{}"

    override suspend fun updateConfig(configJson: String) = Unit

    override suspend fun probeRegistry(target: String): String = "{}"
}

internal class FakeWebUiControl(
    val port: Int,
    var cookies: List<String>,
    override val binder: FakeBinder = FakeBinder(),
) : WebUiControl,
    BinderProxy {
    var ensureStartedCalls = 0
    var mintSessionCalls = 0

    override suspend fun ensureStarted(dockerSocketPath: String): Int {
        ensureStartedCalls++
        if (!binder.alive) throw DeadObjectException()
        return port
    }

    override suspend fun mintLocalSession(): List<String> {
        mintSessionCalls++
        if (!binder.alive) throw DeadObjectException()
        return cookies
    }

    override suspend fun getEngineStatus(): String {
        if (!binder.alive) throw DeadObjectException()
        return """{"running":true}"""
    }
}

internal class FakeWebUiGateway(initial: WebUiClient.State) : WebUiGateway {
    private val _state = MutableStateFlow(initial)
    var reconnectCalls = 0

    override val state: StateFlow<WebUiClient.State> = _state.asStateFlow()

    override fun currentOrNull(): WebUiControl? {
        val connected = _state.value as? WebUiClient.State.Connected ?: return null
        val proxy = connected.control as? BinderProxy ?: return null
        return connected.control.takeIf { proxy.binder.isBinderAlive }
    }

    override fun isAlive(): Boolean = currentOrNull() != null

    override fun reconnect() {
        reconnectCalls++
    }

    fun emit(next: WebUiClient.State) {
        _state.value = next
    }

    suspend fun connect(): WebUiControl {
        val terminal = state.first {
            it is WebUiClient.State.Connected || it is WebUiClient.State.Failed
        }
        return when (terminal) {
            is WebUiClient.State.Connected -> terminal.control
            is WebUiClient.State.Failed -> throw IllegalStateException(terminal.failure.message)
            else -> error("Unexpected state: $terminal")
        }
    }
}

// CookieManager's no-arg constructor is deprecated in Android SDK; required for JVM test doubles.
@Suppress("DEPRECATION")
internal class RecordingCookieManager(private val autoComplete: Boolean = true) : CookieManager() {
    data class PendingCookie(
        val url: String?,
        val cookie: String?,
        val callback: ValueCallback<Boolean>?,
    )

    val events = mutableListOf<String>()
    val pending = ArrayDeque<PendingCookie>()

    override fun setAcceptCookie(accept: Boolean) = Unit

    override fun acceptCookie(): Boolean = true

    override fun setAcceptThirdPartyCookies(webview: WebView?, accept: Boolean) = Unit

    override fun acceptThirdPartyCookies(webview: WebView?): Boolean = false

    override fun setCookie(url: String?, value: String?) {
        events += "setCookieSync:$value"
    }

    override fun setCookie(url: String?, value: String?, callback: ValueCallback<Boolean>?) {
        events += "setCookie:$value"
        if (autoComplete) {
            callback?.onReceiveValue(true)
        } else {
            pending.addLast(PendingCookie(url, value, callback))
        }
    }

    override fun getCookie(url: String?): String? = null

    // Abstract deprecated members of android.webkit.CookieManager require overriding in test stubs.
    @Suppress("OVERRIDE_DEPRECATION")
    override fun removeSessionCookie() = Unit

    override fun removeSessionCookies(callback: ValueCallback<Boolean>?) {
        callback?.onReceiveValue(true)
    }

    // Abstract deprecated members of android.webkit.CookieManager require overriding in test stubs.
    @Suppress("OVERRIDE_DEPRECATION")
    override fun removeAllCookie() = Unit

    override fun removeAllCookies(callback: ValueCallback<Boolean>?) {
        callback?.onReceiveValue(true)
    }

    override fun hasCookies(): Boolean = events.isNotEmpty()

    // Abstract deprecated members of android.webkit.CookieManager require overriding in test stubs.
    @Suppress("OVERRIDE_DEPRECATION")
    override fun removeExpiredCookie() = Unit

    override fun flush() {
        events += "flush"
    }
}

internal class TestLifecycleOwner : LifecycleOwner {
    val registry: LifecycleRegistry = LifecycleRegistry.createUnsafe(this)

    override val lifecycle: Lifecycle get() = registry
}

internal data class RecordedLoadCall(
    val origin: String,
    val url: String,
    val bridge: DashboardBridge,
    val freshSession: Boolean,
)

internal class DashboardHostTestHarness(
    dispatcher: CoroutineDispatcher,
    initialWebUi: FakeWebUiControl,
    val cookieManager: RecordingCookieManager = RecordingCookieManager(autoComplete = true),
    var nowMs: Long = 1_000L,
    val autoCompleteFirstFrame: Boolean = false,
) {
    val gateway = FakeWebUiGateway(WebUiClient.State.Connected(initialWebUi))
    val supervisor = FakeSupervisor()
    val engine = FakeEngineControl()
    val loads = mutableListOf<RecordedLoadCall>()
    val events = cookieManager.events
    var lastUrl: String? = null
    var restoringCount = 0
    var webUiConnectCount = 0

    val processScope = CoroutineScope(SupervisorJob() + dispatcher)
    val host: DashboardHost
    val startupEngine: StartupEngine

    init {
        val engineCompute = TaskCompute(
            name = DashboardStartupTasks.TASK_SUPERVISOR_ENGINE,
            retryOnFailure = true,
        ) {
            DashboardHost.EngineConnection(
                supervisor = supervisor,
                engine = engine,
                socketPath = "/tmp/docker.sock",
                supervisorLease = AutoCloseable {},
            )
        }
        val webUiConnectCompute = TaskCompute(
            name = DashboardStartupTasks.TASK_WEBUI_CONNECT,
            retryOnFailure = true,
        ) {
            webUiConnectCount++
            gateway.connect()
        }
        val loopbackCompute = TaskCompute(
            name = DashboardStartupTasks.TASK_LOOPBACK_DEFAULT_IP,
            dependencies = listOf(DashboardStartupTasks.TASK_SUPERVISOR_ENGINE),
            failurePolicy = FailurePolicy.ISOLATE,
            retryOnFailure = true,
        ) {}
        val webUiReadyCompute = TaskCompute(
            name = DashboardStartupTasks.TASK_WEBUI_READY,
            dependencies = listOf(
                DashboardStartupTasks.TASK_WEBUI_CONNECT,
                DashboardStartupTasks.TASK_SUPERVISOR_ENGINE,
            ),
            retryOnFailure = true,
        ) {
            val webUi = webUiConnectCompute.invoke().result
            val conn = engineCompute.invoke().result
            host.startWebUi(webUi, conn)
        }
        val loadCompute = TaskCompute(
            name = DashboardStartupTasks.TASK_DASHBOARD_LOAD,
            dependencies = listOf(DashboardStartupTasks.TASK_WEBUI_READY),
            retryOnFailure = true,
        ) {
            val session = webUiReadyCompute.invoke().result
            host.loadDashboard(
                session = session,
                cookieManager = cookieManager,
                viewportSize = { IntSize(1080, 2400) },
                postVisualState = { it() },
                loadPage = { origin, url, bridge, fresh ->
                    lastUrl = url
                    events += "load:$url"
                    loads += RecordedLoadCall(origin, url, bridge, fresh)
                    if (autoCompleteFirstFrame) {
                        bridge.completeFirstFrame(sampleDashboardFrame())
                    }
                },
            )
        }

        fun <T> reg(compute: TaskCompute<T>) = TaskRegistration(
            name = compute.name,
            triggers = setOf(Triggers.STARTUP),
            processes = setOf(Processes.MAIN),
            dependencies = compute.dependencies,
            failurePolicy = compute.failurePolicy,
            provider = { compute },
        )

        startupEngine = StartupEngine(
            registrations = listOf(
                reg(engineCompute),
                reg(webUiConnectCompute),
                reg(loopbackCompute),
                reg(webUiReadyCompute),
                reg(loadCompute),
            ).associateBy { it.name },
            currentProcess = "com.github.asl.rosetta",
            packageName = "com.github.asl.rosetta",
        )
        host = DashboardHost(
            startupEngine = startupEngine,
            processScope = processScope,
            webUiGateway = gateway,
            mainDispatcher = dispatcher,
            recoveryBudget = BackendRecoveryBudget(clockMs = { nowMs }),
            discoverSplitServices = false,
            cookieManagerProvider = { cookieManager },
            lastUrlProvider = { lastUrl },
        )
    }

    fun close() {
        host.closeForTest()
        processScope.cancel()
    }
}

internal fun sampleDashboardFrame(dark: Boolean = false) = DashboardBridge.Frame(
    viewWidth = 1080,
    viewHeight = 2400,
    containers = true,
    compact = true,
    title = "Containers",
    titleTop = 120f,
    nav = null,
    navRadius = 0f,
    dark = dark,
    oled = false,
    reduceMotion = true,
)

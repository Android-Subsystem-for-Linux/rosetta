package com.github.asl.rosetta

import android.content.Context
import android.content.ContextWrapper
import android.os.ParcelFileDescriptor
import com.github.asl.container.ExecSessionControl
import com.github.asl.container.ExecSessionListener
import com.github.asl.container.SentryControl
import com.github.asl.container.SentryListener
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.proto.hosted.ExecOverrides
import com.github.asl.proto.hosted.ExecRequest
import com.github.asl.proto.hosted.ExecutorPhase
import com.github.asl.proto.hosted.ExecutorUsageSnapshot
import java.io.File
import java.util.UUID
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json

/**
 * Shared Android instrumentation test fixtures for Supervisor databases, OCI specs, and Sentry IPC.
 */
internal object TestFixtures {
    val DEFAULT_TIMEOUT: Duration = 30.seconds
    val DEFAULT_POLL: Duration = 20.milliseconds

    /**
     * Context isolating Room database storage inside [directory]. When [isolateAppDirs] is true,
     * `dataDir` and `cacheDir` also resolve under [directory] and databases live in `databases/`.
     */
    open class DatabaseContext(
        base: Context,
        private val directory: File,
        private val isolateAppDirs: Boolean = false,
    ) : ContextWrapper(base) {
        override fun getApplicationContext(): Context = this

        override fun getDataDir(): File = if (isolateAppDirs) directory else super.getDataDir()

        override fun getCacheDir(): File = if (isolateAppDirs) {
            File(directory, "cache").apply { mkdirs() }
        } else {
            super.getCacheDir()
        }

        override fun getDatabasePath(name: String): File = if (isolateAppDirs) {
            File(directory, "databases").apply { mkdirs() }.resolve(name)
        } else {
            File(directory, name)
        }
    }

    fun tempDir(parent: File, prefix: String): File =
        File(parent, "$prefix-${UUID.randomUUID()}").apply { check(mkdirs()) }

    fun openDevNull(mode: Int = ParcelFileDescriptor.MODE_READ_WRITE): ParcelFileDescriptor =
        ParcelFileDescriptor.open(File("/dev/null"), mode)

    fun executorLaunch(threads: Int = 2): EmployeeLaunch = EmployeeLaunch(
        EmployeeId(UUID.randomUUID().toString()),
        EmployeeType("executor"),
        ExecutorArguments(threads),
    )

    fun ociSpec(
        root: File,
        args: List<String>,
        env: List<String> = emptyList(),
        mounts: List<OciSpec.Mount> = emptyList(),
        user: OciSpec.User? = null,
        capabilities: List<String> = emptyList(),
        linux: OciSpec.Linux? = null,
    ): String = Json.encodeToString(
        OciSpec(
            ociVersion = "1.0.2",
            root = OciSpec.Root(root.absolutePath),
            process = OciSpec.Process(
                cwd = "/",
                args = args,
                env = env,
                user = user,
                capabilities = if (capabilities.isEmpty()) {
                    null
                } else {
                    OciSpec.Capabilities(
                        bounding = capabilities,
                        effective = capabilities,
                        permitted = capabilities,
                    )
                },
            ),
            mounts = mounts,
            linux = linux,
        ),
    )

    fun runscShellSpec(context: Context, script: String): String {
        val root = File(context.filesDir, "runsc-integration")
        check(File(root, "bin/busybox").canExecute()) {
            "Provide the ordinary rootfs fixture first"
        }
        return ociSpec(root, listOf("/bin/busybox", "sh", "-c", script))
    }

    fun execRequest(vararg argv: String): ExecRequest = ExecRequest.newBuilder()
        .setOverrides(ExecOverrides.newBuilder().addAllArgv(argv.asList()))
        .build()

    suspend fun awaitExit(session: ExecSessionControl, timeout: Duration = DEFAULT_TIMEOUT): Int {
        val exited = CompletableDeferred<Int>()
        session.addListener(
            object : ExecSessionListener {
                override fun onExit(code: Int) {
                    exited.complete(code)
                }
            },
        )
        return withTimeout(timeout) { exited.await() }
    }

    suspend fun awaitExit(
        sentry: SentryControl,
        timeout: Duration = DEFAULT_TIMEOUT,
        start: suspend () -> Unit,
    ): Int {
        val exited = CompletableDeferred<Int>()
        sentry.addListener(
            object : SentryListener {
                override fun onExit(code: Int) {
                    exited.complete(code)
                }
            },
        )
        start()
        return withTimeout(timeout) { exited.await() }
    }

    suspend fun <T : Any> awaitUntil(
        timeout: Duration = DEFAULT_TIMEOUT,
        interval: Duration = DEFAULT_POLL,
        predicate: suspend () -> T?,
    ): T = withTimeout(timeout) {
        var result: T? = null
        while (result == null) {
            result = predicate()
            if (result == null) delay(interval)
        }
        result
    }

    suspend fun awaitCondition(
        timeout: Duration = DEFAULT_TIMEOUT,
        interval: Duration = DEFAULT_POLL,
        condition: suspend () -> Boolean,
    ) = withTimeout(timeout) {
        while (!condition()) delay(interval)
    }

    fun executorsByPhase(
        container: GuestContainer,
        employees: List<EmployeeInfo>,
        phase: ExecutorPhase,
    ): List<EmployeeInfo> {
        val phases = ExecutorUsageSnapshot.parseFrom(container.executorUsage())
            .executorsList
            .associate { it.employeeId to it.phase }
        return employees.filter {
            it.parent == container.employee && phases[it.id.value] == phase
        }
    }
}

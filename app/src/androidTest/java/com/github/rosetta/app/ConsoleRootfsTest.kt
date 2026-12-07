package com.github.rosetta.app

import android.app.Application
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.sys.core.ISentry
import com.github.rosetta.sys.core.ISentryListener
import com.github.rosetta.sys.core.SentryRole
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.SupervisorService
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRequest
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Prepares the example rootfs and runs busybox applets directly via ISupervisor/ISentry. */
class ConsoleRootfsTest {
    @Test
    fun exampleRootfsRunsAppletsThroughSentry() = runBlocking(Dispatchers.IO) {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext.applicationContext as Application
        val (supervisor, unbind) = bindSupervisor(app)
        try {
            val root = RootfsManager.prepareExample(app, instrumentation.context.assets)
            val outputs = StringBuilder()
            val commands = listOf(
                listOf("/bin/busybox", "uname", "-m"),
                listOf("/bin/busybox", "sh", "-c", "echo nested && id"),
            )
            commands.forEachIndexed { index, argv ->
                val (exitCode, out) = runContainer(supervisor, root, argv, index)
                assertEquals(out, 0, exitCode)
                outputs.append(out)
            }
            assertTrue(outputs.contains("aarch64"))
            assertTrue(outputs.contains("nested"))
        } finally {
            unbind()
        }
    }

    private suspend fun bindSupervisor(app: Application): Pair<ISupervisor, () -> Unit> {
        val intent = Intent(app, SupervisorService::class.java)
        app.startForegroundService(intent)
        val ready = CompletableDeferred<ISupervisor>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                ready.complete(ISupervisor.Stub.asInterface(service))
            }

            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        assertTrue(app.bindService(intent, connection, Context.BIND_AUTO_CREATE))
        val supervisor = withTimeout(30.seconds) { ready.await() }
        return supervisor to {
            runCatching { app.unbindService(connection) }.onFailure {}
        }
    }

    private suspend fun runContainer(
        supervisor: ISupervisor,
        rootfs: File,
        argv: List<String>,
        seq: Int,
    ): Pair<Int, String> {
        val id = "console-test-${Process.myPid()}-$seq"
        val outPipe = ParcelFileDescriptor.createPipe()
        val errPipe = ParcelFileDescriptor.createPipe()
        var worker: WorkerId? = null
        return try {
            val spec = Json.encodeToString(
                OciSpec(
                    ociVersion = "1.0.2",
                    root = OciSpec.Root(rootfs.absolutePath),
                    process = OciSpec.Process(
                        cwd = "/",
                        args = argv,
                        env = listOf("PATH=/usr/sbin:/usr/bin:/sbin:/bin"),
                        user = OciSpec.User(0, 0),
                    ),
                    mounts = listOf(
                        OciSpec.Mount("/proc", "proc", "proc"),
                        OciSpec.Mount("/dev", "devtmpfs", "devtmpfs"),
                        OciSpec.Mount("/dev/pts", "devpts", "devpts"),
                        OciSpec.Mount("/tmp", "tmpfs", "tmpfs"),
                    ),
                    linux = OciSpec.Linux(
                        listOf("pid", "mount", "uts", "ipc", "network").map(OciSpec::Namespace),
                    ),
                ),
            )
            val spawned = AsyncReply.await(supervisor) {
                spawn(
                    WorkerRequest(SentryRole.Factory().key, SentryRole.Arguments(id, spec), id),
                    it,
                )
            }
            worker = spawned.id
            val sentry = ISentry.Stub.asInterface(spawned.endpoint)
            AsyncReply.await(sentry) { initialize(it) }
            val stdout = kotlinx.coroutines.coroutineScope {
                val readOut = async(Dispatchers.IO) {
                    ParcelFileDescriptor.AutoCloseInputStream(outPipe[0]).bufferedReader().use {
                        it.readText()
                    }
                }
                val readErr = async(Dispatchers.IO) {
                    ParcelFileDescriptor.AutoCloseInputStream(errPipe[0]).bufferedReader().use {
                        it.readText()
                    }
                }
                val exit = CompletableDeferred<Int>()
                sentry.addListener(object : ISentryListener.Stub() {
                    override fun onExit(code: Int) {
                        exit.complete(code)
                    }
                })
                AsyncReply.await(sentry) { start(arrayOf(null, outPipe[1], errPipe[1]), it) }
                outPipe[1].close()
                errPipe[1].close()
                val code = withTimeout(60.seconds) { exit.await() }
                code to (readOut.await() + readErr.await())
            }
            stdout
        } finally {
            runCatching { outPipe[1].close() }.onFailure {}
            runCatching { errPipe[1].close() }.onFailure {}
            withContext(NonCancellable) {
                runCatching {
                    worker?.let { id -> AsyncReply.await(supervisor) { stopWorker(id, it) } }
                }.onFailure {}
            }
        }
    }
}

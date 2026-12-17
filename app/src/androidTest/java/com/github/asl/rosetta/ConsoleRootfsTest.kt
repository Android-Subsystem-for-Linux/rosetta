package com.github.asl.rosetta

import android.app.Application
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.process.Boss
import com.github.asl.process.BossBinder
import com.github.asl.process.BossService
import com.github.asl.sys.core.SentryControlBinder
import com.github.asl.sys.core.SentryListener
import com.github.asl.sys.core.SentryTrade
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

/** Prepares the example rootfs and runs busybox applets directly via Boss/SentryControl. */
class ConsoleRootfsTest {
    @Test
    fun exampleRootfsRunsAppletsThroughSentry() = runBlocking(Dispatchers.IO) {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext.applicationContext as Application
        val (boss, unbind) = bindBoss(app)
        try {
            val root = RootfsManager.prepareExample(app, instrumentation.context.assets)
            val outputs = StringBuilder()
            val commands = listOf(
                listOf("/bin/busybox", "uname", "-m"),
                listOf("/bin/busybox", "sh", "-c", "echo nested && id"),
            )
            commands.forEachIndexed { index, argv ->
                val (exitCode, out) = runContainer(boss, root, argv, index)
                assertEquals(out, 0, exitCode)
                outputs.append(out)
            }
            assertTrue(outputs.contains("aarch64"))
            assertTrue(outputs.contains("nested"))
        } finally {
            unbind()
        }
    }

    private suspend fun bindBoss(app: Application): Pair<Boss, () -> Unit> {
        val intent = Intent(app, BossService::class.java)
        app.startForegroundService(intent)
        val ready = CompletableDeferred<Boss>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                ready.complete(BossBinder.asClient(service))
            }

            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        assertTrue(app.bindService(intent, connection, Context.BIND_AUTO_CREATE))
        val boss = withTimeout(30.seconds) { ready.await() }
        return boss to {
            runCatching { app.unbindService(connection) }.onFailure {}
        }
    }

    private suspend fun runContainer(
        boss: Boss,
        rootfs: File,
        argv: List<String>,
        seq: Int,
    ): Pair<Int, String> {
        val id = "console-test-${Process.myPid()}-$seq"
        val outPipe = ParcelFileDescriptor.createPipe()
        val errPipe = ParcelFileDescriptor.createPipe()
        var employee: EmployeeId? = null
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
            val spawned = boss.spawn(
                EmployeeRequest(SentryTrade.Factory().key, SentryArguments(id, spec), id),
            )
            employee = spawned.id
            val sentry = SentryControlBinder.asClient(spawned.endpoint)
            sentry.initialize()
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
                sentry.addListener(object : SentryListener {
                    override fun onExit(code: Int) {
                        exit.complete(code)
                    }
                })
                sentry.start(arrayOf(null, outPipe[1], errPipe[1]))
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
                    employee?.let { id -> boss.stopEmployee(id) }
                }.onFailure {}
            }
        }
    }
}

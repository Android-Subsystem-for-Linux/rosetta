/* UI 经 ISupervisor 创建 Sentry Worker、经 ISentry 运行容器;耗时工作在后台执行。 */
package com.github.rosetta.app

import android.app.Application
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.RemoteException
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.github.rosetta.core.ISentry
import com.github.rosetta.core.ISentryListener
import com.github.rosetta.core.ISupervisor
import com.github.rosetta.core.SentryRole
import com.github.rosetta.core.SupervisorService
import com.github.rosetta.core.parcel.WorkerId
import com.github.rosetta.core.parcel.WorkerRequest
import java.io.File
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json

class MainViewModel(app: Application) : AndroidViewModel(app) {

    data class UiState(
        val output: String = "",
        val running: Boolean = false,
        val lastExit: Int? = null,
        val bound: Boolean = false,
    )

    private val _ui = MutableStateFlow(UiState())
    val ui = _ui.asStateFlow()

    @Volatile
    private var supervisor: ISupervisor? = null

    private var seq = 0
    private var bindingRequested = false

    private val conn = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            supervisor = ISupervisor.Stub.asInterface(service)
            _ui.update { it.copy(bound = true) }
        }

        override fun onServiceDisconnected(name: ComponentName) {
            supervisor = null
            _ui.update { it.copy(bound = false) }
        }
    }

    /** 类直 bind SupervisorService(不用 action,不用权限)。 */
    fun bindSupervisor() {
        if (bindingRequested) return
        val ctx = getApplication<Application>()
        val intent = Intent(ctx, SupervisorService::class.java)
        try {
            ctx.startForegroundService(intent)
        } catch (e: SecurityException) {
            append("[无法启动 supervisor: ${e.message}]\n")
            return
        } catch (e: IllegalStateException) {
            append("[无法启动 supervisor: ${e.message}]\n")
            return
        }
        bindingRequested = ctx.bindService(intent, conn, Context.BIND_AUTO_CREATE)
    }

    /** 跑一个 busybox applet。 */
    fun runApplet(appletArgs: List<String>) = runContainer(
        listOf("/bin/busybox") + appletArgs,
        "busybox ${appletArgs.joinToString(" ")}",
    )

    /** 在 guest 的 busybox shell 里执行一条命令。 */
    fun runCommand(command: String) = runContainer(
        listOf("/bin/busybox", "sh", "-c", command),
        command,
    )

    /** 容器三段：创建 Sentry Worker 并启动 init、监听退出；输出经管道回收；结束时停止 Worker。 */
    private fun runContainer(argv: List<String>, display: String) {
        if (_ui.value.running) return
        val api = supervisor ?: run {
            append("[未绑定 supervisor]\n")
            return
        }
        _ui.update {
            it.copy(
                running = true,
                lastExit = null,
                output = it.output + "\n$ $display\n",
            )
        }

        val outPipe = ParcelFileDescriptor.createPipe()
        val errPipe = ParcelFileDescriptor.createPipe()
        startReader(outPipe[0])
        startReader(errPipe[0])

        seq++
        val id = "ui-${Process.myPid()}-$seq"

        viewModelScope.launch(Dispatchers.IO) {
            var worker: WorkerId? = null
            val code = try {
                val rootfs = RootfsManager.prepareExample(getApplication())
                val specJson = buildSpecJson(rootfs, argv)
                val spawned = api.spawn(
                    WorkerRequest(SentryRole.Factory().key, SentryRole.Arguments(id, specJson), id),
                )
                worker = spawned.id
                val c = ISentry.Stub.asInterface(spawned.endpoint)
                c.initialize()
                c.start(arrayOf(null, outPipe[1], errPipe[1]))
                /* Binder 回调完成 Deferred，等待时不占 IO 线程。 */
                val exit = CompletableDeferred<Int>()
                c.addListener(object : ISentryListener.Stub() {
                    override fun onExit(code: Int) {
                        exit.complete(code)
                    }
                })
                exit.await()
            } catch (e: RemoteException) {
                append("[Binder 调用异常: ${e.message}]\n")
                -111
            } catch (e: IOException) {
                append("[IO 异常: ${e.message}]\n")
                -111
            } catch (e: IllegalStateException) {
                append("[调用异常: ${e.message}]\n")
                -111
            } catch (e: IllegalArgumentException) {
                // Supervisor 的参数校验(require)经 Binder 原样传回。
                append("[参数异常: ${e.message}]\n")
                -111
            } finally {
                runCatching { outPipe[1].close() }
                runCatching { errPipe[1].close() }
                runCatching { worker?.let(api::stopWorker) }
            }
            _ui.update {
                it.copy(
                    running = false,
                    lastExit = code,
                    output = it.output + "[退出码 $code]\n",
                )
            }
        }
    }

    private fun buildSpecJson(rootfs: File, argv: List<String>): String = Json.encodeToString(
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
                listOf("pid", "mount", "uts", "ipc", "network").map { OciSpec.Namespace(it) },
            ),
        ),
    )

    private fun append(line: String) {
        _ui.update { it.copy(output = it.output + line) }
    }

    private fun startReader(readEnd: ParcelFileDescriptor) {
        viewModelScope.launch(Dispatchers.IO) {
            try {
                ParcelFileDescriptor.AutoCloseInputStream(readEnd).bufferedReader().use { reader ->
                    reader.forEachLine { line -> append(line + "\n") }
                }
            } catch (_: IOException) {
                readEnd.close()
            }
        }
    }

    override fun onCleared() {
        if (bindingRequested) getApplication<Application>().unbindService(conn)
    }
}

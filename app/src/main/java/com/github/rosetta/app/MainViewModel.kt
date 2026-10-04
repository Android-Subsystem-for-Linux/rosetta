/* UI 经 ISupervisor/IContainer 对象协议管理容器;耗时工作在后台执行。 */
package com.github.rosetta.app

import android.app.Application
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import androidx.lifecycle.AndroidViewModel
import com.github.rosetta.workers.IContainer
import com.github.rosetta.workers.IContainerListener
import com.github.rosetta.workers.ISupervisor
import com.github.rosetta.workers.SupervisorService
import com.github.rosetta.workers.parcel.ContainerParams
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread

class MainViewModel(app: Application) : AndroidViewModel(app) {

    data class UiState(
        val output: String = "",
        val running: Boolean = false,
        val lastExit: Int? = null,
        val bound: Boolean = false,
    )

    private val _ui = MutableStateFlow(UiState())
    val ui = _ui.asStateFlow()

    private val rootfs by lazy { RootfsManager.ensure(app) }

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
        ctx.startForegroundService(intent)
        bindingRequested = ctx.bindService(intent, conn, Context.BIND_AUTO_CREATE)
    }

    /** 跑一个 busybox applet(容器三段:create+start+onExit 监听;
     * 输出经管道回收;终结即 delete) */
    fun runApplet(appletArgs: List<String>) {
        if (_ui.value.running) return
        val api = supervisor ?: run {
            append("[未绑定 supervisor]\n"); return
        }
        _ui.update { it.copy(running = true, lastExit = null,
            output = it.output + "\n$ busybox ${appletArgs.joinToString(" ")}\n") }

        val outPipe = ParcelFileDescriptor.createPipe()
        val errPipe = ParcelFileDescriptor.createPipe()
        startReader(outPipe[0])
        startReader(errPipe[0])

        seq++
        val id = "ui-${Process.myPid()}-$seq"

        thread {
            var container: IContainer? = null
            val code = try {
                val specJson = buildSpecJson(appletArgs)
                container = api.createContainer(ContainerParams(id, specJson))
                val c = container!!
                c.start(arrayOf(null, outPipe[1], errPipe[1]))
                /* 阻塞 wait 由监听+本地 latch 组合(binder 不加超长阻塞调用)。 */
                val exitLatch = CountDownLatch(1)
                val exitCode = AtomicInteger(-1)
                c.addListener(object : IContainerListener.Stub() {
                    override fun onExit(code: Int) {
                        exitCode.set(code)
                        exitLatch.countDown()
                    }
                })
                exitLatch.await()
                exitCode.get()
            } catch (e: Exception) {
                append("[调用异常: ${e.message}]\n"); -111
            } finally {
                runCatching { outPipe[1].close() }
                runCatching { errPipe[1].close() }
                runCatching { container?.delete() }
            }
            _ui.update { it.copy(running = false, lastExit = code,
                output = it.output + "[退出码 $code]\n") }
        }
    }

    private fun buildSpecJson(appletArgs: List<String>): String {
        val namespaces = JSONArray()
        listOf("pid", "mount", "uts", "ipc", "network").forEach { kind ->
            namespaces.put(JSONObject().put("type", kind))
        }
        val mounts = JSONArray()
        listOf(
            Triple("/proc", "proc", "proc"),
            Triple("/dev", "devtmpfs", "devtmpfs"),
            Triple("/dev/pts", "devpts", "devpts"),
            Triple("/tmp", "tmpfs", "tmpfs"),
        ).forEach { (destination, type, source) ->
            mounts.put(JSONObject()
                .put("destination", destination)
                .put("type", type)
                .put("source", source))
        }
        return JSONObject()
            .put("ociVersion", "1.0.2")
            .put("root", JSONObject()
                .put("path", rootfs.dir.absolutePath)
                .put("readonly", false))
            .put("process", JSONObject()
                .put("terminal", false)
                .put("user", JSONObject().put("uid", 0).put("gid", 0))
                .put("args", JSONArray(listOf("/bin/busybox") + appletArgs))
                .put("env", JSONArray(listOf("PATH=/bin")))
                .put("cwd", "/"))
            .put("mounts", mounts)
            .put("linux", JSONObject().put("namespaces", namespaces))
            .toString()
    }

    private fun append(line: String) {
        _ui.update { it.copy(output = it.output + line) }
    }

    private fun startReader(readEnd: ParcelFileDescriptor) {
        thread(isDaemon = true) {
            try {
                ParcelFileDescriptor.AutoCloseInputStream(readEnd).bufferedReader().use { reader ->
                    reader.forEachLine { line -> append(line + "\n") }
                }
            } catch (_: Exception) {
                readEnd.close()
            }
        }
    }

    override fun onCleared() {
        if (bindingRequested) getApplication<Application>().unbindService(conn)
        super.onCleared()
    }
}

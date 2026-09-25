/* UI 通过 gateway 的 AIDL 接口管理容器；耗时工作在后台执行。 */
package com.github.rosetta.app

import android.app.Application
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import androidx.lifecycle.AndroidViewModel
import com.github.rosetta.workers.IRosettaGateway
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONArray
import org.json.JSONObject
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
    private var gateway: IRosettaGateway? = null

    private var seq = 0
    private var bindingRequested = false

    private val conn = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            gateway = IRosettaGateway.Stub.asInterface(service)
            _ui.update { it.copy(bound = true) }
        }

        override fun onServiceDisconnected(name: ComponentName) {
            gateway = null
            _ui.update { it.copy(bound = false) }
        }
    }

    fun bindAdmin() {
        if (bindingRequested) return
        val ctx = getApplication<Application>()
        val intent = Intent("com.github.rosetta.ADMIN")
            .setPackage(ctx.packageName)
        bindingRequested = ctx.bindService(intent, conn, Context.BIND_AUTO_CREATE)
    }

    /** 跑一个 busybox applet(容器三段:create+start+waitExit;
     * 输出经管道回收;终结即 delete) */
    fun runApplet(appletArgs: List<String>) {
        if (_ui.value.running) return
        val api = gateway ?: run {
            append("[未绑定 :gateway]\n"); return
        }
        _ui.update { it.copy(running = true, lastExit = null,
            output = it.output + "\n$ busybox ${appletArgs.joinToString(" ")}\n") }

        val outPipe = ParcelFileDescriptor.createPipe()
        val errPipe = ParcelFileDescriptor.createPipe()
        startReader(outPipe[0])
        startReader(errPipe[0])

        seq++
        val id = "ui-${android.os.Process.myPid()}-$seq"

        thread {
            val code = try {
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
                val specJson = JSONObject()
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
                val rc = api.create(id, specJson, null, outPipe[1], errPipe[1])
                if (rc != 0) {
                    rc
                } else if (api.start(id) != 0) {
                    -22
                } else {
                    api.waitExit(id)
                }
            } catch (e: Exception) {
                append("[AIDL 异常: ${e.message}]\n"); -111
            } finally {
                runCatching { outPipe[1].close() }
                runCatching { errPipe[1].close() }
                runCatching { api.delete(id) }
            }
            _ui.update { it.copy(running = false, lastExit = code,
                output = it.output + "[退出码 $code]\n") }
        }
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

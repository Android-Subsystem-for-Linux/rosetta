/*
 * MainViewModel.kt —— 容器编排:AIDL 客户端(M4 纯 UI 化;OCI 容器面)
 *
 * 主进程零兼容层本体:bindService(:gateway)→ IRosettaGateway 结构化原语
 * (create+start+waitExit 三段;docs/spec/oci.md §3);stdio =
 * createPipe 写端 fd 所有权移交(AIDL in ParcelFileDescriptor →
 * detachFd)。集群/编排全部在 :gateway 与槽位进程内。
 */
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
import java.io.FileInputStream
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

    private val conn = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            gateway = IRosettaGateway.Stub.asInterface(service)
            _ui.value = _ui.value.copy(bound = true)
        }

        override fun onServiceDisconnected(name: ComponentName) {
            gateway = null
            _ui.value = _ui.value.copy(bound = false)
        }
    }

    /** 绑 :gateway(权限已授予后调用;MainActivity 管运行时请求) */
    fun bindAdmin() {
        val ctx = getApplication<Application>()
        val intent = Intent("com.github.rosetta.ADMIN")
            .setPackage(ctx.packageName)
        ctx.bindService(intent, conn, Context.BIND_AUTO_CREATE)
    }

    /** 跑一个 busybox applet(容器三段:create+start+waitExit;
     * 输出经管道回收;终结即 delete) */
    fun runApplet(appletArgs: List<String>) {
        if (_ui.value.running) return
        val api = gateway ?: run {
            append("[未绑定 :gateway]\n"); return
        }
        _ui.value = _ui.value.copy(
            running = true, lastExit = null,
            output = _ui.value.output + "\n$ busybox ${appletArgs.joinToString(" ")}\n")

        val outPipe = ParcelFileDescriptor.createPipe()
        val errPipe = ParcelFileDescriptor.createPipe()
        startReader(outPipe[0])
        startReader(errPipe[0])

        // ContainerSpec protojson(oci.md §3/§4;字段 camelCase)
        seq++
        val id = "ui-${android.os.Process.myPid()}-$seq"
        val args = (listOf("/bin/busybox") + appletArgs)
            .joinToString("\", \"") { it.replace("\"", "\\\"") }
        val specJson = """{"rootPath":"${rootfs.dir.absolutePath}",""" +
            """"args":["$args"],"env":["PATH=/bin"],"cwd":"/"}"""

        thread {
            val code = try {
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
                runCatching { api.delete(id) }
            }
            _ui.value = _ui.value.copy(
                running = false, lastExit = code,
                output = _ui.value.output + "[退出码 $code]\n")
        }
    }

    private fun append(line: String) {
        _ui.value = _ui.value.copy(output = _ui.value.output + line)
    }

    private fun startReader(readEnd: ParcelFileDescriptor) {
        thread(isDaemon = true) {
            try {
                FileInputStream(readEnd.fileDescriptor).bufferedReader().forEachLine { line ->
                    _ui.value = _ui.value.copy(output = _ui.value.output + line + "\n")
                }
            } catch (_: Exception) {
                /* 容器结束,写端随载体死亡关闭 → EOF */
            }
        }
    }
}

package com.github.asl.devtools

import android.content.Context
import android.content.res.Resources
import android.net.Uri
import android.os.Binder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.asl.binder.discovery.BinderDiscovery
import com.github.asl.foundation.io.openPipe
import com.github.asl.foundation.os.BaseContentProvider
import com.github.asl.foundation.split.ApkServiceLoader
import com.google.protobuf.Empty
import io.grpc.Status
import java.io.ByteArrayInputStream
import java.io.FileNotFoundException
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeSource
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch

/**
 * CLI bootstrap, host binary download, and shared Boss binding entry in `:boss` (so active CLI
 * sessions share the sole FGS lifetime and avoid Cached App Freezer); code remains strictly
 * decoupled over public Binder RPC (`Boss`). All read paths hand out pipes so APK assets and
 * attach results travel the same way.
 */
class DevToolsProvider : BaseContentProvider("仅支持接入回执、宿主下载与帮助") {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val sessions = mutableMapOf<Pair<Int, String>, Job>()
    private lateinit var application: Context
    private lateinit var connector: BossConnector
    private lateinit var discovery: BinderDiscovery

    override fun onCreate(): Boolean {
        application = requireNotNull(context).applicationContext
        connector = BossConnector(application, scope)
        discovery = BinderDiscovery.get(application)
        return true
    }

    // Synchronous Provider boundary; validate Binder identity before entering the process scope.
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        require(mode == "r") { "仅支持只读读取: $mode" }
        val caller = Binder.getCallingUid()
        check(caller == Process.myUid() || caller == Process.SHELL_UID || caller == 0) {
            "CLI 调用者无权限: $caller"
        }
        return when (uri.pathSegments.firstOrNull()) {
            ATTACH -> attachResult(uri)
            HOST -> hostBinary(uri)
            HELP -> help(uri)
            else -> throw FileNotFoundException("未知路径: ${uri.path}")
        }
    }

    // A failed attach is part of the protobuf result, never a binary stream error.
    @Suppress("TooGenericExceptionCaught")
    private fun attachResult(uri: Uri): ParcelFileDescriptor {
        val result = try {
            val segments = uri.pathSegments
            require(uri.query == null && uri.fragment == null) { "引导路径不接受参数: $uri" }
            require(
                segments.size == 3 &&
                    segments[2].isNotEmpty() &&
                    uri.path == "/$ATTACH/${segments[1]}/${segments[2]}",
            ) {
                "非法引导路径: ${uri.path}"
            }
            val port = requireNotNull(segments[1].toIntOrNull()) { "非法接入端口: ${segments[1]}" }
            require(port in MIN_PORT..MAX_PORT) { "非法接入端口: ${segments[1]}" }
            attach(port, segments[2])
            AttachResult.newBuilder()
                .setAccepted(Empty.getDefaultInstance())
                .build()
        } catch (error: Exception) {
            AttachResult.newBuilder().setError(error.stackTraceToString()).build()
        }
        return openPipe(scope, ByteArrayInputStream(result.toByteArray()))
    }

    // The Fat APE host binary is streamed through a fresh pipe per download (refreshing
    // AssetManager on miss in case split_devtools was installed after :boss started).
    private fun hostBinary(uri: Uri): ParcelFileDescriptor {
        val segments = uri.pathSegments
        require(
            segments.size == 2 && segments[1] == HOST_BINARY &&
                uri.path == "/$HOST/$HOST_BINARY" && uri.query == null &&
                uri.fragment == null,
        ) {
            "非法下载路径: ${uri.path}"
        }
        val path = "$HOST/$HOST_BINARY"
        val asset = try {
            application.assets.open(path)
        } catch (error: FileNotFoundException) {
            val refreshed = ApkServiceLoader.freshPackageContext(application)
            if (refreshed === application) {
                throw FileNotFoundException("APK 缺少 $path: ${error.message}")
                    .apply { initCause(error) }
            }
            try {
                refreshed.assets.open(path)
            } catch (retryError: FileNotFoundException) {
                throw FileNotFoundException("APK 缺少 $path: ${retryError.message}")
                    .apply { initCause(retryError) }
            }
        }
        return openPipe(scope, asset)
    }

    // The adb surface is also read by people, not only by devtools: `/help` repeats the paths
    // the dispatch above accepts, so a shell caller can use them without the binary in hand. Its
    // text is a string resource in split_devtools, following the device locale natively.
    private fun help(uri: Uri): ParcelFileDescriptor {
        require(uri.path == "/$HELP" && uri.query == null && uri.fragment == null) {
            "非法帮助路径: ${uri.path}"
        }
        val authority = authority(application)
        val text = try {
            application.getString(R.string.devtools_provider_help, authority)
        } catch (error: Resources.NotFoundException) {
            val refreshed = ApkServiceLoader.freshPackageContext(application)
            if (refreshed === application) throw error
            refreshed.getString(R.string.devtools_provider_help, authority)
        }
        return openPipe(scope, text.toByteArray().inputStream())
    }

    private fun attach(port: Int, token: String) {
        val key = port to token
        val task = synchronized(sessions) {
            check(scope.isActive) { "Provider 已关闭" }
            sessions[key] ?: scope.launch(start = CoroutineStart.LAZY) {
                serve(port, token)
            }.also { sessions[key] = it }
        }
        task.start()
    }

    // A session failure must not cancel other CLI clients or management work.
    @Suppress("TooGenericExceptionCaught")
    private suspend fun serve(port: Int, token: String) {
        val started = TimeSource.Monotonic.markNow()
        val task = currentCoroutineContext().job
        try {
            while (true) {
                val remaining = STARTUP_TIMEOUT - started.elapsedNow()
                if (remaining <= Duration.ZERO) return
                val session = DevToolsSession(connector, discovery, port, token)
                try {
                    session.run(remaining)
                    return
                } catch (error: Exception) {
                    currentCoroutineContext().ensureActive()
                    val code = Status.fromThrowable(error).code
                    if (session.commandStarted || code !in RETRY_CODES) throw error
                    delay(RETRY_DELAY)
                }
            }
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            Log.w(TAG, "CLI 接入终止", error)
        } finally {
            synchronized(sessions) { sessions.remove(port to token, task) }
        }
    }

    override fun shutdown() {
        scope.cancel("Provider 已关闭")
        if (::connector.isInitialized) connector.close()
        super.shutdown()
    }

    companion object {
        fun authority(context: Context): String = "${context.packageName}.devtools"

        private val STARTUP_TIMEOUT = 90.seconds
        private val RETRY_DELAY = 0.25.seconds
        private val RETRY_CODES =
            setOf(Status.Code.UNAVAILABLE, Status.Code.ABORTED, Status.Code.DEADLINE_EXCEEDED)
        private const val TAG = "DevToolsProvider"
        private const val ATTACH = "attach"
        private const val HOST = "host"
        private const val HOST_BINARY = "devtools"
        private const val HELP = "help"
        private const val MIN_PORT = 1
        private const val MAX_PORT = 65535
    }
}

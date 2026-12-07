package com.github.rosetta.devtools

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.net.Uri
import android.os.Binder
import android.os.DeadObjectException
import android.os.ParcelFileDescriptor
import android.os.Process
import com.github.rosetta.worker.IOUtils
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.ProcessState
import com.github.rosetta.worker.parcel.SpawnedWorker
import com.github.rosetta.worker.parcel.WorkerRequest
import java.io.ByteArrayInputStream
import java.io.FileNotFoundException
import java.io.PrintWriter
import java.io.StringWriter
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeout

/**
 * Thin CLI entry in `:devtools` (no Hilt, no gRPC, no long-lived background tasks). Serves
 * `/host/devtools` and `/help` locally without waking `:supervisor`, and dispatches `/attach`
 * into the on-demand [DevToolsRole] Worker bound by `SupervisorService`.
 */
class DevToolsProvider : ContentProvider() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val workerMutex = Mutex()
    private var cachedWorker: IDevTools? = null
    private lateinit var application: Context
    private lateinit var connector: SupervisorConnector

    override fun onCreate(): Boolean {
        application = requireNotNull(context).applicationContext
        connector = SupervisorConnector(application, scope)
        return true
    }

    // Synchronous Provider boundary; validate Binder identity before entering the process scope.
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        require(mode == "r") { "仅支持只读读取: $mode" }
        val caller = Binder.getCallingUid()
        check(caller == Process.myUid() || caller == SHELL_UID || caller == 0) {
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
            val accepted = runBlocking(scope.coroutineContext) { attach(port, segments[2]) }
            if (accepted) {
                RunscEdgeProto.AttachResult.newBuilder()
                    .setAccepted(RunscEdgeProto.AttachAccepted.getDefaultInstance())
                    .build()
            } else {
                RunscEdgeProto.AttachResult.newBuilder()
                    .setNeedSupervisor(RunscEdgeProto.AttachNeedSupervisor.getDefaultInstance())
                    .build()
            }
        } catch (error: Exception) {
            RunscEdgeProto.AttachResult.newBuilder().setError(errorText(error)).build()
        }
        return IOUtils.openPipe(ByteArrayInputStream(result.toByteArray()))
    }

    // The Fat APE host binary stays compressed in the APK, so it is read as a stream and
    // written into a fresh pipe: no cache, no shared offset, one open per download.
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
            throw FileNotFoundException("APK 缺少 $path: ${error.message}")
        }
        return IOUtils.openPipe(asset)
    }

    // The adb surface is also read by people, not only by devtools: `/help` repeats the paths
    // the dispatch above accepts, so a shell caller can use them without the binary in hand. Its
    // text is a string resource, so it follows the device locale like the rest of the app.
    private fun help(uri: Uri): ParcelFileDescriptor {
        require(uri.path == "/$HELP" && uri.query == null && uri.fragment == null) {
            "非法帮助路径: ${uri.path}"
        }
        val authority = "${application.packageName}.devtools"
        val text = application.getString(R.string.devtools_provider_help, authority)
        return IOUtils.openPipe(text.toByteArray().inputStream())
    }

    private fun errorText(error: Exception): String {
        val writer = StringWriter()
        PrintWriter(writer).use { error.printStackTrace(it) }
        return writer.toString()
    }

    private suspend fun attach(port: Int, token: String): Boolean {
        val supervisor = connector.connect() ?: return false
        return dispatchToWorker(supervisor, port, token)
    }

    private suspend fun dispatchToWorker(
        supervisor: ISupervisor,
        port: Int,
        token: String,
    ): Boolean {
        repeat(2) { attempt ->
            val worker = try {
                ensureWorker(supervisor)
            } catch (error: DeadObjectException) {
                if (!supervisor.asBinder().isBinderAlive) return false
                throw error
            }
            try {
                AsyncReply.await(worker) { attach(port, token, supervisor, it) }
                return true
            } catch (error: DeadObjectException) {
                workerMutex.withLock { if (cachedWorker === worker) cachedWorker = null }
                if (!supervisor.asBinder().isBinderAlive) return false
                if (attempt == 1) throw error
            }
        }
        error("unreachable")
    }

    private suspend fun ensureWorker(supervisor: ISupervisor): IDevTools = workerMutex.withLock {
        cachedWorker?.takeIf { it.asBinder().isBinderAlive }?.let { return it }
        cachedWorker = null
        withTimeout<IDevTools>(WORKER_READY_TIMEOUT) {
            while (true) {
                val existing = AsyncReply.awaitOrNull(supervisor) {
                    find(DevToolsRole.WORKER_NAME, it)
                }
                if (existing != null) {
                    val endpoint = existing.endpoint?.takeIf { it.isBinderAlive }
                    if (endpoint != null) {
                        val worker = checkNotNull(IDevTools.Stub.asInterface(endpoint))
                        cachedWorker = worker
                        return@withTimeout worker
                    }
                    if (existing.info.state == ProcessState.DEAD) {
                        AsyncReply.await(supervisor) { stopWorker(existing.info.id, it) }
                    } else {
                        delay(WORKER_POLL_DELAY)
                    }
                    continue
                }
                val spawned: SpawnedWorker = try {
                    AsyncReply.await(supervisor) {
                        spawn(
                            WorkerRequest(
                                DevToolsRole.KEY,
                                DevToolsRole.Arguments,
                                DevToolsRole.WORKER_NAME,
                            ),
                            it,
                        )
                    }
                } catch (error: IllegalStateException) {
                    val raced = AsyncReply.awaitOrNull(supervisor) {
                        find(DevToolsRole.WORKER_NAME, it)
                    }
                    if (raced != null) {
                        delay(WORKER_POLL_DELAY)
                        continue
                    }
                    throw error
                }
                val worker = checkNotNull(IDevTools.Stub.asInterface(spawned.endpoint))
                cachedWorker = worker
                return@withTimeout worker
            }
            error("unreachable")
        }
    }

    override fun shutdown() {
        scope.cancel("Provider 已关闭")
        if (::connector.isInitialized) connector.close()
        super.shutdown()
    }

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor = throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    override fun getType(uri: Uri): String = throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    override fun insert(uri: Uri, values: ContentValues?): Uri =
        throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int =
        throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    companion object {
        private val WORKER_READY_TIMEOUT = 8.seconds
        private val WORKER_POLL_DELAY = 50.milliseconds
        private const val SHELL_UID = 2000 // Process.SHELL_UID is unavailable on API26.
        private const val ATTACH = "attach"
        private const val HOST = "host"
        private const val HOST_BINARY = "devtools"
        private const val HELP = "help"
        private const val MIN_PORT = 1
        private const val MAX_PORT = 65535
    }
}

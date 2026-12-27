package com.github.asl.rosetta.webui

import android.content.Intent
import android.os.IBinder
import android.os.Process
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import com.github.asl.foundation.io.AssetSliceLocation
import com.github.asl.foundation.io.AssetSlices
import com.github.asl.foundation.os.AndroidCaCertStore
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.rosetta.webui.gobind.webui.Server
import com.github.asl.rosetta.webui.gobind.webui.start
import java.io.File
import java.io.IOException
import java.util.TimeZone
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Standalone app-layer service running the local dashboard Go backend inside `:webui`.
 * Intentionally decoupled from `framework/process` so `:main` binds it directly at launch.
 */
class WebUiService : LifecycleService() {
    private val lifecycleMutex = Mutex()
    private val stateLock = Any()
    private var serverDeferred: CompletableDeferred<Server>? = null
    private var startJob: Job? = null
    private var activeServer: Server? = null
    private var destroying = false

    private val control = object : WebUiControl {
        override suspend fun ensureStarted(dockerSocketPath: String): Int =
            getOrStartServer(dockerSocketPath).await().port()

        override suspend fun mintLocalSession(): List<String> =
            awaitRunningServer().mintLocalSession()

        override suspend fun getEngineStatus(): String = awaitRunningServer().engineStatus()
    }

    override fun onCreate() {
        super.onCreate()
        // Release builds clear dumpable, blocking Go from reading /proc/self/auxv.
        Os.prctl(OsConstants.PR_SET_DUMPABLE, 1, 0, 0, 0)
    }

    override fun onBind(intent: Intent): IBinder {
        super.onBind(intent)
        return WebUiControlBinder.asBinder(control, lifecycleScope)
    }

    override fun onDestroy() {
        val toStop: Server?
        val job: Job?
        synchronized(stateLock) {
            destroying = true
            toStop = activeServer
            activeServer = null
            job = startJob
            startJob = null
        }
        job?.cancel()
        super.onDestroy()
        if (toStop != null) {
            stopWithTimeout(toStop)
        }
        // Exit cleanly so Go global runtime state never lingers across service restarts.
        Process.killProcess(Process.myPid())
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    private suspend fun getOrStartServer(dockerSocketPath: String): CompletableDeferred<Server> =
        lifecycleMutex.withLock {
            val existing = serverDeferred
            if (existing != null &&
                !existing.isCancelled &&
                !(existing.isCompleted && existing.getCompletionExceptionOrNull() != null)
            ) {
                return@withLock existing
            }
            check(!synchronized(stateLock) { destroying }) {
                "WebUiService is shutting down"
            }
            val deferred = CompletableDeferred<Server>()
            serverDeferred = deferred
            val job = lifecycleScope.launch(Dispatchers.IO) {
                try {
                    val server = startBackend(dockerSocketPath)
                    val accepted = synchronized(stateLock) {
                        if (destroying) {
                            false
                        } else {
                            activeServer = server
                            true
                        }
                    }
                    if (!accepted) {
                        stopWithTimeout(server)
                        deferred.cancel()
                        return@launch
                    }
                    deferred.complete(server)
                } catch (cancel: CancellationException) {
                    deferred.completeExceptionally(cancel)
                    throw cancel
                } catch (error: Throwable) {
                    deferred.completeExceptionally(error)
                }
            }
            synchronized(stateLock) { startJob = job }
            deferred
        }

    private suspend fun awaitRunningServer(): Server {
        val deferred = lifecycleMutex.withLock { serverDeferred }
            ?: error("WebUiService backend has not been started")
        return deferred.await()
    }

    private suspend fun startBackend(dockerSocketPath: String): Server {
        val app = ProcessContext.application
        val dataDir = ensureDir(File(app.filesDir, DATA_DIR_NAME))
        val projectsDir = ensureDir(File(app.filesDir, PROJECTS_DIR_NAME))
        val apkPath = app.applicationInfo.sourceDir
        val fontsLocation = withContext(Dispatchers.IO) {
            try {
                AssetSlices.locateErofsSlice(app, FONTS_IMAGE_NAME)
            } catch (error: IOException) {
                Log.w(
                    TAG,
                    "Failed locating $FONTS_IMAGE_NAME; /__rosetta_fonts/ will return 404",
                    error,
                )
                AssetSliceLocation(path = "", offset = 0L, length = 0L)
            } catch (error: ErrnoException) {
                Log.w(
                    TAG,
                    "Failed locating $FONTS_IMAGE_NAME; /__rosetta_fonts/ will return 404",
                    error,
                )
                AssetSliceLocation(path = "", offset = 0L, length = 0L)
            }
        }
        val secrets = WebUiCredentials.loadOrCreate(app)
        val timezone = TimeZone.getDefault().id
        val caCertsPem = withContext(Dispatchers.IO) { loadCaCerts() }
        val host = WebUiHostBridge(app)
        return start(
            dataDir = dataDir,
            projectsDir = projectsDir,
            dockerSocketPath = dockerSocketPath,
            apkPath = apkPath,
            fontsPath = fontsLocation.path,
            fontsOffset = fontsLocation.offset,
            fontsLength = fontsLocation.length,
            adminUsername = secrets.username,
            adminPassword = secrets.password,
            encryptionKey = secrets.encryptionKey,
            timezone = timezone,
            caCertsPEM = caCertsPem,
            host = host,
        )
    }

    private fun ensureDir(dir: File): String {
        check(dir.isDirectory || dir.mkdirs()) { "Cannot create directory ${dir.path}" }
        return dir.canonicalPath
    }

    private fun loadCaCerts(): ByteArray = try {
        AndroidCaCertStore().loadPemBundle()
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (error: Throwable) {
        Log.w(TAG, "Failed to load AndroidCAStore; falling back to Go default cert lookup", error)
        ByteArray(0)
    }

    private fun stopWithTimeout(server: Server) {
        val thread = Thread(
            {
                try {
                    server.stop()
                } catch (error: Throwable) {
                    Log.w(TAG, "Error stopping webui backend", error)
                }
            },
            "webui-shutdown",
        )
        thread.isDaemon = true
        thread.start()
        try {
            thread.join(STOP_TIMEOUT_MS)
            if (thread.isAlive) {
                Log.w(TAG, "Timed out after ${STOP_TIMEOUT_MS}ms waiting for webui backend stop")
            }
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
    }

    private companion object {
        const val TAG = "WebUiService"
        const val DATA_DIR_NAME = "webui"
        const val PROJECTS_DIR_NAME = "projects"
        const val FONTS_IMAGE_NAME = "fonts.erofs"
        const val STOP_TIMEOUT_MS = 5_000L
    }
}

package com.github.rosetta.app

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.net.Uri
import android.os.IBinder
import android.util.Log
import android.webkit.CookieManager
import com.github.rosetta.core.IEngine
import com.github.rosetta.core.ISupervisor
import com.github.rosetta.core.SupervisorService
import java.io.File
import java.io.FilterInputStream
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

/** Boots Supervisor, loads the bundled Arcane OCI image and starts the container. */
class ArcaneBootstrap(private val context: Context) {
    /** A running Arcane container and the credentials its admin account was created with. */
    class Session(
        val engine: IEngine,
        val docker: DockerSocketClient,
        private val secrets: ArcaneCredentials.Secrets,
        private val unbindAction: () -> Unit,
    ) : AutoCloseable {
        val origin = ARCANE_ORIGIN
        val landingUrl = "$ARCANE_ORIGIN/containers"

        /**
         * Signs the page in. The WebView's session cookie is kept while Arcane accepts it or can
         * refresh it; otherwise the admin account logs in. Cookies Arcane issues go into the
         * WebView's jar, which the requests made here do not share.
         */
        suspend fun signIn() {
            val jar = CookieManager.getInstance()
            val issued = withContext(Dispatchers.IO) {
                authenticate(jar.getCookie(ARCANE_ORIGIN))
            }
            if (issued.isEmpty()) return
            for (cookie in issued) jar.setCookie(ARCANE_ORIGIN, cookie)
            jar.flush()
        }

        override fun close() = unbindAction()

        private class Reply(val status: Int, val text: String, val cookies: List<String>) {
            val ok = status in 200..299
        }

        /** Returns the cookies to store; none when the existing session is still valid. */
        private fun authenticate(cookie: String?): List<String> {
            if (cookie != null) {
                if (fetch("GET", "/api/auth/me", cookie).ok) return emptyList()
                val refreshed = fetch("POST", "/api/auth/refresh", cookie, "{}")
                if (refreshed.ok && refreshed.cookies.isNotEmpty()) return refreshed.cookies
            }
            val payload = buildJsonObject {
                put("username", secrets.username)
                put("password", secrets.password)
            }.toString()
            val login = fetch("POST", "/api/auth/login", null, payload)
            check(login.ok) { "Arcane auto-login failed (${login.status}): ${login.text}" }
            check(login.cookies.isNotEmpty()) { "Arcane login returned no Set-Cookie headers" }
            return login.cookies
        }

        private fun fetch(
            method: String,
            path: String,
            cookie: String?,
            body: String? = null,
        ): Reply {
            val connection = URL("$ARCANE_ORIGIN$path").openConnection() as HttpURLConnection
            connection.requestMethod = method
            connection.connectTimeout = REQUEST_TIMEOUT_MS
            connection.readTimeout = REQUEST_TIMEOUT_MS
            cookie?.let { connection.setRequestProperty("Cookie", it) }
            try {
                if (body != null) {
                    connection.doOutput = true
                    connection.setRequestProperty("Content-Type", "application/json")
                    connection.outputStream.use { it.write(body.toByteArray()) }
                }
                val status = connection.responseCode
                val ok = status in 200..299
                val stream = if (ok) connection.inputStream else connection.errorStream
                val text = stream?.bufferedReader()?.use { it.readText() }.orEmpty()
                val cookies = connection.headerFields
                    .filterKeys { it.equals("Set-Cookie", ignoreCase = true) }
                    .values.flatten()
                return Reply(status, text, cookies)
            } finally {
                connection.disconnect()
            }
        }
    }

    @Serializable
    private data class BundledImage(val imageRef: String, val digest: String)

    private val appContext = context.applicationContext
    private val json = Json { ignoreUnknownKeys = true }

    /**
     * Brings the bundled Arcane container up and waits until it answers. [onStatus] gets each
     * stage label and [onProgress] the share of the image written while it is imported; both
     * are called on the IO thread.
     */
    suspend fun ensureReady(onStatus: (Int) -> Unit, onProgress: (Float) -> Unit): Session {
        var release: (() -> Unit)? = null
        return try {
            withContext(Dispatchers.IO) {
                val (supervisor, unbind) = bindSupervisor()
                release = unbind
                val engine = awaitEngine(supervisor)
                val socketPath = engine.socketPath()
                val docker = DockerSocketClient(socketPath)
                awaitDockerPing(docker)
                ensureLoopbackDefaultIp(engine)

                val bundled = readBundledImage()
                ensureImageLoaded(docker, bundled, onStatus, onProgress)
                val secrets = ArcaneCredentials.loadOrCreate(appContext)
                val projectsDir = ensureProjectsDir()

                onStatus(R.string.status_starting_dashboard)
                ensureArcaneContainer(docker, bundled.imageRef, socketPath, projectsDir, secrets)
                awaitArcaneHealth(docker)
                Session(engine, docker, secrets, unbind)
            }
        } catch (error: Throwable) {
            release?.invoke()
            throw error
        }
    }

    private suspend fun bindSupervisor(): Pair<ISupervisor, () -> Unit> {
        val intent = Intent(appContext, SupervisorService::class.java)
        appContext.startForegroundService(intent)
        val ready = CompletableDeferred<ISupervisor>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                ready.complete(ISupervisor.Stub.asInterface(service))
            }

            override fun onServiceDisconnected(name: ComponentName) {
                if (!ready.isCompleted) {
                    ready.completeExceptionally(IllegalStateException("Supervisor disconnected"))
                }
            }
        }
        // While the UI is in front, AMS gives a BIND_IMPORTANT service the client's top-app
        // scheduling group, and the Supervisor's own BIND_IMPORTANT passes it on to the workers.
        // In the foreground group the scheduler keeps their bursty threads on the little cores.
        val flags = Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT
        check(appContext.bindService(intent, connection, flags)) {
            "Failed to bind SupervisorService"
        }
        val unbind = { appContext.unbindService(connection) }
        return try {
            withTimeout(ENGINE_TIMEOUT) { ready.await() } to unbind
        } catch (error: Throwable) {
            unbind()
            throw error
        }
    }

    private suspend fun awaitEngine(supervisor: ISupervisor): IEngine =
        withTimeout(ENGINE_TIMEOUT) {
            while (true) {
                val endpoint = supervisor.find(ENGINE_ROLE_NAME)?.endpoint
                if (endpoint != null) return@withTimeout IEngine.Stub.asInterface(endpoint)
                delay(POLL_INTERVAL)
            }
            @Suppress("UNREACHABLE_CODE")
            error("Engine did not become ready")
        }

    private suspend fun awaitDockerPing(docker: DockerSocketClient) = withTimeout(ENGINE_TIMEOUT) {
        while (true) {
            val ok = runCatching { docker.get("/_ping").code == 200 }.getOrDefault(false)
            if (ok) return@withTimeout
            delay(POLL_INTERVAL)
        }
    }

    private fun ensureLoopbackDefaultIp(engine: IEngine) {
        runCatching {
            val raw = engine.readConfig().trim()
            val parsed = json.parseToJsonElement(raw.ifEmpty { "{}" }).jsonObject
            if (parsed.containsKey("ip")) return
            val updated = buildJsonObject {
                for ((k, v) in parsed) put(k, v)
                put("ip", JsonPrimitive("127.0.0.1"))
            }
            engine.updateConfig(updated.toString())
        }.onFailure { error ->
            Log.w(TAG, "Unable to set default daemon ip=127.0.0.1", error)
        }
    }

    private fun readBundledImage(): BundledImage =
        appContext.assets.open(IMAGE_META_ASSET).bufferedReader().use { reader ->
            json.decodeFromString<BundledImage>(reader.readText())
        }

    private fun ensureImageLoaded(
        docker: DockerSocketClient,
        bundled: BundledImage,
        onStatus: (Int) -> Unit,
        onProgress: (Float) -> Unit,
    ) {
        val inspect = docker.get("/images/${Uri.encode(bundled.imageRef)}/json")
        if (inspect.code == 200) return
        check(inspect.code == 404) {
            "Inspecting bundled image ${bundled.imageRef} failed (${inspect.code}): ${inspect.body}"
        }

        onStatus(R.string.status_loading_image)
        // The build stores the tar uncompressed, so it opens as a file descriptor with a length.
        val response = appContext.assets.openFd(IMAGE_TAR_ASSET).use { afd ->
            afd.createInputStream().use { input ->
                docker.postStream(
                    "/images/load?quiet=1",
                    "application/x-tar",
                    afd.length,
                    Progress(input, afd.length, onProgress),
                )
            }
        }
        check(response.code == 200) {
            "docker load failed (${response.code}): ${response.body}"
        }
        check(!response.body.contains("\"errorDetail\"")) {
            "docker load returned error: ${response.body}"
        }
    }

    private fun ensureProjectsDir(): String {
        val dir = File(appContext.filesDir, "projects")
        check(dir.isDirectory || dir.mkdirs()) { "Cannot create projects dir ${dir.path}" }
        return dir.canonicalPath
    }

    private fun ensureArcaneContainer(
        docker: DockerSocketClient,
        imageRef: String,
        socketPath: String,
        projectsDir: String,
        secrets: ArcaneCredentials.Secrets,
    ) {
        val existing = docker.get("/containers/$CONTAINER_NAME/json")
        var needsCreate = existing.code == 404
        var alreadyRunning = false
        if (existing.code == 200) {
            val inspected = json.parseToJsonElement(existing.body).jsonObject
            val currentImage = inspected["Config"]?.jsonObject?.get("Image")?.jsonPrimitive?.content
            alreadyRunning = inspected["State"]?.jsonObject?.get("Running")
                ?.jsonPrimitive?.booleanOrNull == true
            if (currentImage != imageRef) {
                if (alreadyRunning) {
                    runCatching { docker.postJson("/containers/$CONTAINER_NAME/stop?t=5") }
                }
                val removed = docker.delete("/containers/$CONTAINER_NAME?force=true")
                check(removed.code in setOf(200, 204, 404)) {
                    "Failed to remove old Arcane container (${removed.code}): ${removed.body}"
                }
                if (currentImage != null) removeReplacedImage(docker, currentImage)
                needsCreate = true
                alreadyRunning = false
            }
        } else if (existing.code != 404) {
            error("Inspecting Arcane container failed (${existing.code}): ${existing.body}")
        }

        if (needsCreate) {
            val spec = buildContainerSpec(imageRef, socketPath, projectsDir, secrets)
            val created = docker.postJson("/containers/create?name=$CONTAINER_NAME", spec)
            check(created.code == 201) {
                "Creating Arcane container failed (${created.code}): ${created.body}"
            }
        }

        if (!alreadyRunning) {
            val started = docker.postJson("/containers/$CONTAINER_NAME/start")
            check(started.code in setOf(204, 304)) {
                "Starting Arcane container failed (${started.code}): ${started.body}"
            }
        }
    }

    /** Each APK bundles a differently tagged image; drop the one the old container ran on. */
    private fun removeReplacedImage(docker: DockerSocketClient, imageRef: String) {
        val removed = docker.delete("/images/${Uri.encode(imageRef)}")
        // 404: already gone; 409: still used by a container the user created from it.
        check(removed.code in setOf(200, 404, 409)) {
            "Removing replaced image $imageRef failed (${removed.code}): ${removed.body}"
        }
    }

    private fun buildContainerSpec(
        imageRef: String,
        socketPath: String,
        projectsDir: String,
        secrets: ArcaneCredentials.Secrets,
    ): String = buildJsonObject {
        put("Image", imageRef)
        putJsonObject("ExposedPorts") {
            putJsonObject("$ARCANE_PORT/tcp") {}
        }
        putJsonArray("Env") {
            add(JsonPrimitive("ARCANE_PORT=$ARCANE_PORT"))
            add(JsonPrimitive("ARCANE_ENVIRONMENT=production"))
            add(JsonPrimitive("ARCANE_IN_CONTAINER=true"))
            add(JsonPrimitive("ARCANE_ENCRYPTION_KEY=${secrets.encryptionKey}"))
            add(JsonPrimitive("ARCANE_DEFAULT_ADMIN_USERNAME=${secrets.username}"))
            add(JsonPrimitive("ARCANE_DEFAULT_ADMIN_PASSWORD=${secrets.password}"))
            add(JsonPrimitive("ARCANE_PROJECTS_DIRECTORY=$projectsDir"))
            add(JsonPrimitive("ARCANE_UPDATE_CHECK_ENABLED=false"))
            add(JsonPrimitive("ARCANE_ANALYTICS_ENABLED=false"))
            add(JsonPrimitive("GOMEMLIMIT=256MiB"))
            add(JsonPrimitive("PUID=0"))
            add(JsonPrimitive("PGID=0"))
            add(JsonPrimitive("DOCKER_HOST=unix:///var/run/docker.sock"))
            add(JsonPrimitive("TZ=UTC"))
        }
        putJsonObject("HostConfig") {
            put(
                "Binds",
                buildJsonArray {
                    add(JsonPrimitive("$socketPath:/var/run/docker.sock"))
                    add(JsonPrimitive("rosetta-ui-data:/app/data"))
                    add(JsonPrimitive("$projectsDir:$projectsDir"))
                },
            )
            putJsonObject("PortBindings") {
                putJsonArray("$ARCANE_PORT/tcp") {
                    add(
                        buildJsonObject {
                            put("HostIp", "127.0.0.1")
                            put("HostPort", ARCANE_PORT.toString())
                        },
                    )
                }
            }
            putJsonObject("RestartPolicy") {
                put("Name", "unless-stopped")
            }
        }
    }.toString()

    private suspend fun awaitArcaneHealth(docker: DockerSocketClient) =
        withTimeout(ARCANE_START_TIMEOUT) {
            var checks = 0
            while (true) {
                val healthy = runCatching {
                    val conn = URL("$ARCANE_ORIGIN/api/health")
                        .openConnection() as HttpURLConnection
                    conn.connectTimeout = 2_000
                    conn.readTimeout = 2_000
                    try {
                        conn.responseCode in 200..299
                    } finally {
                        conn.disconnect()
                    }
                }.getOrDefault(false)
                if (healthy) return@withTimeout
                checks++
                if (checks % HEALTH_LIVENESS_INTERVAL == 0) checkContainerStillRunning(docker)
                delay(POLL_INTERVAL)
            }
        }

    private fun checkContainerStillRunning(docker: DockerSocketClient) {
        val resp = docker.get("/containers/$CONTAINER_NAME/json")
        if (resp.code != 200) return
        val state = json.parseToJsonElement(resp.body).jsonObject["State"]?.jsonObject ?: return
        val status = state["Status"]?.jsonPrimitive?.content ?: return
        if (status == "exited" || status == "dead") {
            val exitCode = state["ExitCode"]?.jsonPrimitive?.content ?: "?"
            val logs = runCatching {
                docker.get("/containers/$CONTAINER_NAME/logs?stdout=true&stderr=true&tail=30").body
            }.getOrDefault("")
            throw IOException("Arcane container $status (exit $exitCode): ${logs.takeLast(500)}")
        }
    }

    /** Reports how much of the image tar has been written to dockerd. */
    private class Progress(
        input: InputStream,
        private val length: Long,
        private val report: (Float) -> Unit,
    ) : FilterInputStream(input) {
        private var read = 0L

        override fun read(): Int = super.read().also { if (it >= 0) advance(1) }

        override fun read(b: ByteArray, off: Int, len: Int): Int =
            super.read(b, off, len).also { if (it > 0) advance(it) }

        private fun advance(count: Int) {
            val before = read * 100 / length
            read += count
            if (read * 100 / length != before) report(read.toFloat() / length)
        }
    }

    companion object {
        const val ARCANE_PORT = 3552
        const val ARCANE_ORIGIN = "http://127.0.0.1:$ARCANE_PORT"
        private const val ENGINE_ROLE_NAME = "engine"
        private const val CONTAINER_NAME = "rosetta-ui"
        private const val IMAGE_META_ASSET = "ui-image.json"
        private const val IMAGE_TAR_ASSET = "ui-image.tar"
        private const val TAG = "ArcaneBootstrap"
        private const val HEALTH_LIVENESS_INTERVAL = 25
        private val POLL_INTERVAL = 100.milliseconds
        private val ENGINE_TIMEOUT = 45.seconds
        private val ARCANE_START_TIMEOUT = 120.seconds
        private const val REQUEST_TIMEOUT_MS = 10_000
    }
}

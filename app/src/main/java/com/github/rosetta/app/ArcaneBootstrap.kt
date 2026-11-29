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
import java.io.FileNotFoundException
import java.io.IOException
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

/** Boots Supervisor, loads the bundled Arcane OCI image, starts the container, and logs in. */
class ArcaneBootstrap(private val context: Context) {
    data class Session(
        val origin: String,
        val landingUrl: String,
        val engine: IEngine,
        val docker: DockerSocketClient,
        private val unbindAction: () -> Unit,
    ) : AutoCloseable {
        override fun close() = unbindAction()
    }

    @Serializable
    private data class BundledImage(val imageRef: String, val digest: String)

    private val appContext = context.applicationContext
    private val json = Json { ignoreUnknownKeys = true }

    suspend fun ensureReady(onStatus: (Int) -> Unit): Session {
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
                ensureImageLoaded(docker, bundled, onStatus)
                val secrets = ArcaneCredentials.loadOrCreate(appContext)
                val projectsDir = ensureProjectsDir()

                onStatus(R.string.status_starting_dashboard)
                ensureArcaneContainer(docker, bundled.imageRef, socketPath, projectsDir, secrets)
                awaitArcaneHealth(docker)
                onStatus(R.string.status_signing_in)
                ensureAuthenticated(secrets)

                Session(ARCANE_ORIGIN, "$ARCANE_ORIGIN/containers", engine, docker, unbind)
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
    ) {
        val inspect = docker.get("/images/${Uri.encode(bundled.imageRef)}/json")
        if (inspect.code == 200) return
        check(inspect.code == 404) {
            "Inspecting bundled image ${bundled.imageRef} failed (${inspect.code}): ${inspect.body}"
        }

        onStatus(R.string.status_loading_image)
        val response = try {
            appContext.assets.openFd(IMAGE_TAR_ASSET).use { afd ->
                afd.createInputStream().use { input ->
                    docker.postStream(
                        "/images/load?quiet=1",
                        "application/x-tar",
                        afd.length,
                        input,
                    )
                }
            }
        } catch (_: FileNotFoundException) {
            appContext.assets.open(IMAGE_TAR_ASSET).use { input ->
                docker.postStream("/images/load?quiet=1", "application/x-tar", -1L, input)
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

    private suspend fun ensureAuthenticated(secrets: ArcaneCredentials.Secrets) {
        val cookies = withContext(Dispatchers.Main) {
            CookieManager.getInstance().getCookie(ARCANE_ORIGIN).orEmpty()
        }
        if (cookies.isNotBlank() && (hasValidSession(cookies) || refreshAndStoreCookies(cookies))) {
            return
        }
        loginAndStoreCookies(secrets)
    }

    private fun hasValidSession(cookieHeader: String): Boolean = runCatching {
        val conn = URL("$ARCANE_ORIGIN/api/auth/me").openConnection() as HttpURLConnection
        conn.requestMethod = "GET"
        conn.connectTimeout = 5_000
        conn.readTimeout = 5_000
        conn.setRequestProperty("Cookie", cookieHeader)
        try {
            conn.responseCode in 200..299
        } finally {
            conn.disconnect()
        }
    }.getOrDefault(false)

    private suspend fun refreshAndStoreCookies(cookieHeader: String): Boolean {
        val cookies = runCatching {
            val conn = URL("$ARCANE_ORIGIN/api/auth/refresh").openConnection() as HttpURLConnection
            conn.requestMethod = "POST"
            conn.connectTimeout = 5_000
            conn.readTimeout = 5_000
            conn.doOutput = true
            conn.setRequestProperty("Content-Type", "application/json")
            conn.setRequestProperty("Cookie", cookieHeader)
            try {
                conn.outputStream.use { it.write("{}".toByteArray(Charsets.UTF_8)) }
                if (conn.responseCode !in 200..299) return@runCatching emptyList()
                extractSetCookies(conn)
            } finally {
                conn.disconnect()
            }
        }.getOrDefault(emptyList())
        if (cookies.isEmpty()) return false
        storeCookies(cookies)
        return true
    }

    private suspend fun loginAndStoreCookies(secrets: ArcaneCredentials.Secrets) {
        val payload = buildJsonObject {
            put("username", secrets.username)
            put("password", secrets.password)
        }.toString().toByteArray(Charsets.UTF_8)

        val conn = URL("$ARCANE_ORIGIN/api/auth/login").openConnection() as HttpURLConnection
        conn.requestMethod = "POST"
        conn.connectTimeout = 10_000
        conn.readTimeout = 10_000
        conn.doOutput = true
        conn.setRequestProperty("Content-Type", "application/json")
        try {
            conn.outputStream.use { it.write(payload) }
            val code = conn.responseCode
            val body = runCatching {
                val stream = if (code in 200..299) conn.inputStream else conn.errorStream
                stream?.bufferedReader()?.readText().orEmpty()
            }.getOrDefault("")
            check(code in 200..299) { "Arcane auto-login failed ($code): $body" }

            val cookies = extractSetCookies(conn)
            check(cookies.isNotEmpty()) { "Arcane login returned no Set-Cookie headers" }
            storeCookies(cookies)
        } finally {
            conn.disconnect()
        }
    }

    private fun extractSetCookies(conn: HttpURLConnection): List<String> = conn.headerFields.entries
        .filter { (key, _) -> key.equals("Set-Cookie", ignoreCase = true) }
        .flatMap { it.value }

    private suspend fun storeCookies(cookies: List<String>) {
        withContext(Dispatchers.Main) {
            val manager = CookieManager.getInstance()
            manager.setAcceptCookie(true)
            for (cookie in cookies) {
                manager.setCookie(ARCANE_ORIGIN, cookie)
            }
            manager.flush()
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
    }
}

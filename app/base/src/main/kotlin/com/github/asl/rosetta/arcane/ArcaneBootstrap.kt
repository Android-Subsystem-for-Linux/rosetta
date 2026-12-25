package com.github.asl.rosetta.arcane

import android.content.Context
import android.net.Uri
import android.system.Os
import android.system.OsConstants
import android.webkit.CookieManager
import com.github.asl.binder.BinderRpc
import com.github.asl.foundation.io.writeAtomic0600
import com.github.asl.process.Supervisor
import com.github.asl.process.SupervisorClient
import com.github.asl.rosetta.R
import com.github.asl.sys.engine.EngineControl
import com.github.asl.sys.engine.EngineControlBinder
import dagger.hilt.android.qualifiers.ApplicationContext
import java.io.File
import java.io.FilterInputStream
import java.io.IOException
import java.io.InputStream
import java.util.TimeZone
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import javax.inject.Inject
import javax.inject.Singleton
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeSource
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody

/** Boots Supervisor, loads the bundled Arcane OCI image, and starts the container. */
@Singleton
class ArcaneBootstrap @Inject constructor(
    @ApplicationContext context: Context,
    private val baseHttpClient: OkHttpClient,
) {
    private val requestHttpClient = baseHttpClient.newBuilder()
        .connectTimeout(REQUEST_TIMEOUT.inWholeMilliseconds, TimeUnit.MILLISECONDS)
        .readTimeout(REQUEST_TIMEOUT.inWholeMilliseconds, TimeUnit.MILLISECONDS)
        .build()

    private val healthHttpClient = baseHttpClient.newBuilder()
        .connectTimeout(HEALTH_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        .readTimeout(HEALTH_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        .build()

    @Serializable
    data class BundledImage(val imageRef: String, val digest: String)

    data class LaunchConfig(
        val bundled: BundledImage,
        val secrets: ArcaneCredentials.Secrets,
        val projectsDir: String,
    )

    @Serializable
    private data class LoginRequest(val username: String, val password: String)

    @Serializable
    private data class ContainerInspect(
        @SerialName("Config") val config: ContainerInspectConfig? = null,
        @SerialName("State") val state: ContainerInspectState? = null,
    )

    @Serializable
    private data class ContainerInspectConfig(
        @SerialName("Image") val image: String? = null,
        @SerialName("Labels") val labels: Map<String, String> = emptyMap(),
    )

    @Serializable
    private data class ContainerInspectState(
        @SerialName("Running") val running: Boolean = false,
        @SerialName("Status") val status: String? = null,
        @SerialName("ExitCode") val exitCode: Int? = null,
    )

    @Serializable
    private data class HostPortBinding(
        @SerialName("HostIp") val hostIp: String,
        @SerialName("HostPort") val hostPort: String,
    )

    @Serializable
    private data class RestartPolicySpec(@SerialName("Name") val name: String)

    @Serializable
    private data class ContainerHostConfig(
        @SerialName("Binds") val binds: List<String>,
        @SerialName("PortBindings") val portBindings: Map<String, List<HostPortBinding>>,
        @SerialName("RestartPolicy") val restartPolicy: RestartPolicySpec,
    )

    @Serializable
    private data class ContainerCreateSpec(
        @SerialName("Image") val image: String,
        @SerialName("Labels") val labels: Map<String, String>,
        @SerialName("ExposedPorts") val exposedPorts: Map<String, JsonObject>,
        @SerialName("Env") val env: List<String>,
        @SerialName("HostConfig") val hostConfig: ContainerHostConfig,
    )

    /** Live Binder connection to `:supervisor` and the persistent Docker engine employee. */
    class EngineConnection(
        val supervisor: Supervisor,
        val engine: EngineControl,
        val socketPath: String,
        val docker: DockerSocketClient,
        private val supervisorLease: AutoCloseable,
    ) : AutoCloseable {
        private val closed = AtomicBoolean(false)

        fun isAlive(): Boolean = !closed.get() &&
            BinderRpc.binderOf(supervisor).isBinderAlive &&
            BinderRpc.binderOf(engine).isBinderAlive

        override fun close() {
            if (!closed.compareAndSet(false, true)) return
            docker.close()
            supervisorLease.close()
        }
    }

    /** A running Arcane container and the credentials its admin account was created with. */
    class Session(
        val connection: EngineConnection,
        private val secrets: ArcaneCredentials.Secrets,
        private val httpClient: OkHttpClient,
    ) : AutoCloseable {
        val supervisor: Supervisor get() = connection.supervisor
        val engine: EngineControl get() = connection.engine
        val docker: DockerSocketClient get() = connection.docker
        val landingUrl = "$ARCANE_ORIGIN/containers"

        fun isAlive(): Boolean = connection.isAlive()

        /**
         * Signs the browser in and writes any issued `Set-Cookie` headers into [cookieManager]
         * so the WebView loads an authenticated session directly.
         */
        suspend fun signIn(cookieManager: CookieManager) {
            val issued = withContext(Dispatchers.IO) {
                authenticate(cookieManager.getCookie(ARCANE_ORIGIN))
            }
            syncResponseCookies(cookieManager, ARCANE_ORIGIN, issued)
        }

        override fun close() = connection.close()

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
            val payload = JSON.encodeToString(LoginRequest(secrets.username, secrets.password))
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
            val reqBody = body?.toRequestBody(JSON_MEDIA_TYPE)
            val request = Request.Builder()
                .url("$ARCANE_ORIGIN$path")
                .method(method, reqBody)
                .apply { cookie?.let { header("Cookie", it) } }
                .build()
            httpClient.newCall(request).execute().use { response ->
                return Reply(
                    status = response.code,
                    text = response.body.string(),
                    cookies = response.headers("Set-Cookie"),
                )
            }
        }
    }

    private val appContext = context.applicationContext
    private val connectionLock = Any()
    private var connectionGeneration = 0L
    private var activeConnection: EngineConnection? = null

    fun loadLaunchConfig(): LaunchConfig = LaunchConfig(
        bundled = readBundledImage(),
        secrets = ArcaneCredentials.loadOrCreate(appContext),
        projectsDir = ensureProjectsDir(),
    )

    private fun readBundledImage(): BundledImage =
        appContext.assets.open(IMAGE_META_ASSET).bufferedReader().use { reader ->
            JSON.decodeFromString<BundledImage>(reader.readText())
        }

    private fun ensureProjectsDir(): String {
        val dir = File(appContext.filesDir, "projects")
        check(dir.isDirectory || dir.mkdirs()) { "Cannot create projects dir ${dir.path}" }
        return dir.canonicalPath
    }

    suspend fun connectEngine(): EngineConnection {
        val generation = synchronized(connectionLock) { connectionGeneration }
        val lease = SupervisorClient.acquire(startForeground = true)
        val connection = try {
            val supervisor = withTimeout(ENGINE_TIMEOUT) { lease.awaitSupervisor() }
            val engine = awaitEngine(supervisor)
            val socketPath = engine.socketPath()
            EngineConnection(
                supervisor = supervisor,
                engine = engine,
                socketPath = socketPath,
                docker = DockerSocketClient(socketPath, baseHttpClient),
                supervisorLease = lease,
            )
        } catch (error: Throwable) {
            lease.close()
            throw error
        }
        val stale: EngineConnection?
        val superseded: Boolean
        synchronized(connectionLock) {
            if (connectionGeneration != generation) {
                superseded = true
                stale = connection
            } else {
                superseded = false
                stale = activeConnection
                activeConnection = connection
            }
        }
        runCatching { stale?.close() }.onFailure {}
        if (superseded) {
            throw CancellationException("Engine connection invalidated during retry")
        }
        return connection
    }

    /** Releases any active or in-flight [EngineConnection] lease on retry or backend reset. */
    fun releaseConnection() {
        val previous = synchronized(connectionLock) {
            connectionGeneration++
            activeConnection.also { activeConnection = null }
        }
        runCatching { previous?.close() }.onFailure {}
    }

    suspend fun ensureLoopbackDefaultIp(engine: EngineControl) {
        val raw = engine.readConfig().trim()
        val parsed = JSON.parseToJsonElement(raw.ifEmpty { "{}" }).jsonObject
        if (parsed.containsKey("ip")) return
        val updated = buildJsonObject {
            for ((k, v) in parsed) put(k, v)
            put("ip", JsonPrimitive("127.0.0.1"))
        }
        engine.updateConfig(updated.toString())
    }

    suspend fun ensureContainerReady(
        connection: EngineConnection,
        config: LaunchConfig,
        onStatus: (Int) -> Unit,
        onProgress: (Float) -> Unit,
    ): Session {
        val existing = awaitContainerInspect(connection.docker)
        check(existing.code == 200 || existing.code == 404) {
            "Inspecting Arcane container failed (${existing.code}): ${existing.body}"
        }
        val inspected = if (existing.code == 200) {
            JSON.decodeFromString<ContainerInspect>(existing.body)
        } else {
            null
        }
        if (inspected?.config?.image != config.bundled.imageRef) {
            ensureImageLoaded(connection.docker, config.bundled, onStatus, onProgress)
        }
        onStatus(R.string.status_starting_dashboard)
        val secretsDir = ensureSecretsDir()
        val alreadyRunning = inspected?.let {
            it.config?.image == config.bundled.imageRef &&
                it.config.labels[LABEL_ARCANE] == "true" &&
                it.state?.running == true
        } == true
        if (alreadyRunning) {
            awaitArcaneHealth(connection.docker)
            return Session(connection, config.secrets, requestHttpClient)
        }
        stageSecretFiles(secretsDir, config.secrets)
        try {
            ensureArcaneContainer(
                connection.docker,
                inspected,
                config.bundled.imageRef,
                connection.socketPath,
                config.projectsDir,
                secretsDir.canonicalPath,
                config.secrets,
            )
            awaitArcaneHealth(connection.docker)
        } finally {
            wipeSecretFiles(secretsDir)
        }
        return Session(connection, config.secrets, requestHttpClient)
    }

    private suspend fun awaitEngine(supervisor: Supervisor): EngineControl =
        withTimeout(ENGINE_TIMEOUT) {
            var interval = POLL_INITIAL_INTERVAL
            var endpoint = supervisor.find(ENGINE_ROLE_NAME)?.endpoint
            while (endpoint == null) {
                delay(interval)
                interval = nextPollInterval(interval)
                endpoint = supervisor.find(ENGINE_ROLE_NAME)?.endpoint
            }
            EngineControlBinder.asClient(endpoint)
        }

    /**
     * Waits until dockerd answers on its Unix socket by inspecting the dashboard container
     * directly, avoiding separate `/_ping` and `/images/.../json` round-trips when the container
     * already exists on the bundled image.
     */
    private suspend fun awaitContainerInspect(
        docker: DockerSocketClient,
    ): DockerSocketClient.Response = withTimeout(ENGINE_TIMEOUT) {
        var interval = POLL_INITIAL_INTERVAL
        var response: DockerSocketClient.Response? = null
        while (response == null) {
            response = try {
                docker.get("/containers/$CONTAINER_NAME/json")
            } catch (_: IOException) {
                null
            }
            if (response == null) {
                delay(interval)
                interval = nextPollInterval(interval)
            }
        }
        response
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

    private fun ensureSecretsDir(): File {
        val dir = File(appContext.dataDir, "run/arcane-secrets")
        check(dir.isDirectory || dir.mkdirs()) { "Cannot create secrets dir ${dir.path}" }
        Os.chmod(dir.path, OsConstants.S_IRWXU)
        return dir
    }

    private fun stageSecretFiles(dir: File, secrets: ArcaneCredentials.Secrets) {
        writeAtomic0600(
            File(dir, SECRET_FILE_ENCRYPTION_KEY),
            secrets.encryptionKey.toByteArray(Charsets.UTF_8),
        )
        writeAtomic0600(
            File(dir, SECRET_FILE_ADMIN_PASSWORD),
            secrets.password.toByteArray(Charsets.UTF_8),
        )
    }

    private fun wipeSecretFiles(dir: File) {
        File(dir, SECRET_FILE_ENCRYPTION_KEY).delete()
        File(dir, SECRET_FILE_ADMIN_PASSWORD).delete()
    }

    private fun ensureArcaneContainer(
        docker: DockerSocketClient,
        inspected: ContainerInspect?,
        imageRef: String,
        socketPath: String,
        projectsDir: String,
        secretsHostDir: String,
        secrets: ArcaneCredentials.Secrets,
    ) {
        var needsCreate = inspected == null
        var alreadyRunning = false
        if (inspected != null) {
            val currentImage = inspected.config?.image
            val hasSelfLabel = inspected.config?.labels?.get(LABEL_ARCANE) == "true"
            alreadyRunning = inspected.state?.running == true
            if (currentImage != imageRef || !hasSelfLabel) {
                if (alreadyRunning) {
                    runCatching { docker.postJson("/containers/$CONTAINER_NAME/stop?t=5") }
                        .onFailure {}
                }
                val removed = docker.delete("/containers/$CONTAINER_NAME?force=true")
                check(removed.code in setOf(200, 204, 404)) {
                    "Failed to remove old Arcane container (${removed.code}): ${removed.body}"
                }
                if (currentImage != null && currentImage != imageRef) {
                    removeReplacedImage(docker, currentImage)
                }
                needsCreate = true
                alreadyRunning = false
            }
        }

        if (needsCreate) {
            val spec = buildContainerSpec(
                imageRef,
                socketPath,
                projectsDir,
                secretsHostDir,
                secrets,
            )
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
        secretsHostDir: String,
        secrets: ArcaneCredentials.Secrets,
    ): String {
        val portKey = "$ARCANE_PORT/tcp"
        val spec = ContainerCreateSpec(
            image = imageRef,
            labels = mapOf(
                LABEL_ARCANE to "true",
                LABEL_ARCANE_UPDATER to "false",
            ),
            exposedPorts = mapOf(portKey to JsonObject(emptyMap())),
            env = listOf(
                "ARCANE_PORT=$ARCANE_PORT",
                "ARCANE_ENVIRONMENT=production",
                "ARCANE_IN_CONTAINER=true",
                "ARCANE_ENCRYPTION_KEY_FILE=$CONTAINER_SECRETS_DIR/$SECRET_FILE_ENCRYPTION_KEY",
                "ARCANE_DEFAULT_ADMIN_USERNAME=${secrets.username}",
                "ARCANE_DEFAULT_ADMIN_PASSWORD_FILE=" +
                    "$CONTAINER_SECRETS_DIR/$SECRET_FILE_ADMIN_PASSWORD",
                "ARCANE_PROJECTS_DIRECTORY=$projectsDir",
                "ARCANE_UPDATE_CHECK_ENABLED=false",
                "ARCANE_ANALYTICS_ENABLED=false",
                "GOMEMLIMIT=256MiB",
                "PUID=0",
                "PGID=0",
                "DOCKER_HOST=unix:///var/run/docker.sock",
                "TZ=${TimeZone.getDefault().id}",
            ),
            hostConfig = ContainerHostConfig(
                binds = listOf(
                    "$socketPath:/var/run/docker.sock",
                    "rosetta-ui-data:/app/data",
                    "$projectsDir:$projectsDir",
                    "$secretsHostDir:$CONTAINER_SECRETS_DIR:ro",
                ),
                portBindings = mapOf(
                    portKey to listOf(HostPortBinding("127.0.0.1", ARCANE_PORT.toString())),
                ),
                restartPolicy = RestartPolicySpec("no"),
            ),
        )
        return JSON.encodeToString(spec)
    }

    private suspend fun awaitArcaneHealth(docker: DockerSocketClient) =
        withTimeout(ARCANE_START_TIMEOUT) {
            val request = Request.Builder().url("$ARCANE_ORIGIN/api/health").get().build()
            var lastLivenessCheck = TimeSource.Monotonic.markNow()
            var interval = POLL_INITIAL_INTERVAL
            while (true) {
                val healthy = runCatching {
                    healthHttpClient.newCall(request).execute().use { it.isSuccessful }
                }.getOrDefault(false)
                if (healthy) return@withTimeout
                if (lastLivenessCheck.elapsedNow() >= HEALTH_LIVENESS_INTERVAL) {
                    checkContainerStillRunning(docker)
                    lastLivenessCheck = TimeSource.Monotonic.markNow()
                }
                delay(interval)
                interval = nextPollInterval(interval)
            }
        }

    private fun checkContainerStillRunning(docker: DockerSocketClient) {
        val resp = docker.get("/containers/$CONTAINER_NAME/json")
        if (resp.code != 200) return
        val state = JSON.decodeFromString<ContainerInspect>(resp.body).state ?: return
        val status = state.status ?: return
        if (status == "exited" || status == "dead") {
            val exitCode = state.exitCode?.toString() ?: "?"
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
        private const val ARCANE_SCHEME = "http"
        private const val ARCANE_HOST = "127.0.0.1"
        const val ARCANE_PORT = 3552

        /**
         * Loopback only. Direct connections use `Proxy.NO_PROXY`: the platform `ProxySelector`
         * routes 127.0.0.1 to a Wi-Fi proxy whose exclusion list omits loopback.
         */
        const val ARCANE_ORIGIN = "$ARCANE_SCHEME://$ARCANE_HOST:$ARCANE_PORT"

        fun isSameOrigin(uri: Uri): Boolean = isSameOrigin(uri.scheme, uri.host, uri.port)

        fun isSameOrigin(scheme: String?, host: String?, port: Int): Boolean =
            scheme == ARCANE_SCHEME && host == ARCANE_HOST && port == ARCANE_PORT

        fun syncResponseCookies(cookieManager: CookieManager, url: String, cookies: List<String>) {
            if (cookies.isEmpty()) return
            for (cookie in cookies) cookieManager.setCookie(url, cookie)
            cookieManager.flush()
        }

        private val JSON = Json { ignoreUnknownKeys = true }
        private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()
        private const val HEALTH_TIMEOUT_MS = 2_000L
        private const val ENGINE_ROLE_NAME = "engine"
        private const val CONTAINER_NAME = "rosetta-ui"
        private const val LABEL_ARCANE = "com.getarcaneapp.arcane"
        private const val LABEL_ARCANE_UPDATER = "com.getarcaneapp.arcane.updater"
        private const val CONTAINER_SECRETS_DIR = "/run/secrets"
        private const val SECRET_FILE_ENCRYPTION_KEY = "encryption_key"
        private const val SECRET_FILE_ADMIN_PASSWORD = "admin_password"
        private const val IMAGE_META_ASSET = "ui-image.json"
        private const val IMAGE_TAR_ASSET = "ui-image.tar"
        private val HEALTH_LIVENESS_INTERVAL = 2_500.milliseconds
        private val POLL_INITIAL_INTERVAL = 25.milliseconds
        private val POLL_MAX_INTERVAL = 250.milliseconds
        private val ENGINE_TIMEOUT = 45.seconds
        private val ARCANE_START_TIMEOUT = 120.seconds
        private val REQUEST_TIMEOUT = 10.seconds

        private fun nextPollInterval(current: Duration): Duration =
            (current * 2).coerceAtMost(POLL_MAX_INTERVAL)
    }
}

package buildlogic.cache

import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.security.MessageDigest
import java.time.Duration

/**
 * Bazel HTTP remote cache client (`http://` and `https://`) speaking `/ac/<sha256>` and
 * `/cas/<sha256>` with the same REAPI v2 `ActionResult` + CAS blob layout as [GrpcReapiCacheClient].
 */
class HttpBazelCacheClient(endpoint: String, private val headers: Map<String, String>) :
    RemoteCacheClient {
    override val protocolName: String = "HTTP"

    private val baseUrl: String = endpoint.trimEnd('/')
    private val httpClient: HttpClient = HttpClient.newBuilder()
        .connectTimeout(Duration.ofSeconds(15))
        .followRedirects(HttpClient.Redirect.NORMAL)
        .build()

    override fun fetch(actionKey: String, maxBytes: Long, sink: File): Boolean {
        val action = ReapiWire.actionIdentity(actionKey)
        val acReq = newRequest("$baseUrl/ac/${action.digest.hash}", META_TIMEOUT).GET().build()
        val acResp = httpClient.send(acReq, HttpResponse.BodyHandlers.ofByteArray())
        if (acResp.statusCode() == 404) return false
        ensureSuccess(acResp.statusCode(), "GET /ac/${action.digest.hash}")

        val actionResult = ReapiWire.decodeActionResult(acResp.body())
        val blobDigest = actionResult.outputFiles.firstOrNull()?.digest ?: return false
        if (blobDigest.hash.length != 64 || blobDigest.sizeBytes < 0 ||
            blobDigest.sizeBytes > maxBytes
        ) {
            return false
        }

        return downloadCas(blobDigest, maxBytes, sink)
    }

    override fun store(actionKey: String, payload: File, blobDigest: ReapiWire.Digest) {
        val action = ReapiWire.actionIdentity(actionKey)
        if (!casExists(blobDigest.hash)) {
            val putBlob = newRequest("$baseUrl/cas/${blobDigest.hash}", STREAM_TIMEOUT)
                .header("Content-Type", "application/octet-stream")
                .PUT(HttpRequest.BodyPublishers.ofFile(payload.toPath()))
                .build()
            val resp = httpClient.send(putBlob, HttpResponse.BodyHandlers.discarding())
            ensureSuccess(resp.statusCode(), "PUT /cas/${blobDigest.hash}")
        }

        try {
            if (!casExists(action.digest.hash)) {
                val putAction = newRequest("$baseUrl/cas/${action.digest.hash}", META_TIMEOUT)
                    .header("Content-Type", "application/octet-stream")
                    .PUT(HttpRequest.BodyPublishers.ofByteArray(action.actionBytes))
                    .build()
                val resp = httpClient.send(putAction, HttpResponse.BodyHandlers.discarding())
                ensureSuccess(resp.statusCode(), "PUT /cas/${action.digest.hash}")
            }
        } catch (e: IOException) {
            if (isAuthFailure(e)) throw e
        }

        val actionResultBytes = ReapiWire.encodeActionResult(
            ReapiWire.ENTRY_OUTPUT_PATH,
            blobDigest,
        )
        val putAc = newRequest("$baseUrl/ac/${action.digest.hash}", META_TIMEOUT)
            .header("Content-Type", "application/octet-stream")
            .PUT(HttpRequest.BodyPublishers.ofByteArray(actionResultBytes))
            .build()
        val acResp = httpClient.send(putAc, HttpResponse.BodyHandlers.discarding())
        ensureSuccess(acResp.statusCode(), "PUT /ac/${action.digest.hash}")
    }

    override fun isAuthFailure(error: Throwable): Boolean {
        var cur: Throwable? = error
        while (cur != null) {
            if (cur is HttpStatusException) {
                return cur.statusCode == 401 || cur.statusCode == 403
            }
            cur = cur.cause
        }
        return false
    }

    override fun close() = Unit

    private fun downloadCas(digest: ReapiWire.Digest, maxBytes: Long, sink: File): Boolean {
        val casReq = newRequest("$baseUrl/cas/${digest.hash}", STREAM_TIMEOUT).GET().build()
        val casResp = httpClient.send(casReq, HttpResponse.BodyHandlers.ofInputStream())
        if (casResp.statusCode() == 404) {
            casResp.body().close()
            return false
        }
        if (casResp.statusCode() !in 200..299) {
            casResp.body().close()
            throw HttpStatusException(casResp.statusCode(), "GET /cas/${digest.hash}")
        }

        val md = MessageDigest.getInstance("SHA-256")
        var total = 0L
        val buf = ByteArray(64 * 1024)
        casResp.body().use { input ->
            BufferedOutputStream(FileOutputStream(sink)).use { out ->
                while (true) {
                    val n = input.read(buf)
                    if (n < 0) break
                    total += n
                    if (total > maxBytes) {
                        return false
                    }
                    md.update(buf, 0, n)
                    out.write(buf, 0, n)
                }
            }
        }

        val actualHash = ReapiWire.toHex(md.digest())
        if (total != digest.sizeBytes || actualHash != digest.hash) {
            throw IOException(
                "HTTP CAS digest mismatch for ${digest.hash}: " +
                    "expected ${digest.sizeBytes}B/${digest.hash}, got ${total}B/$actualHash",
            )
        }
        return true
    }

    private fun casExists(hash: String): Boolean {
        val head = newRequest("$baseUrl/cas/$hash", META_TIMEOUT)
            .method("HEAD", HttpRequest.BodyPublishers.noBody())
            .build()
        val resp = httpClient.send(head, HttpResponse.BodyHandlers.discarding())
        if (resp.statusCode() == 404) return false
        ensureSuccess(resp.statusCode(), "HEAD /cas/$hash")
        return true
    }

    private fun newRequest(url: String, timeout: Duration): HttpRequest.Builder {
        val builder = HttpRequest.newBuilder(URI.create(url)).timeout(timeout)
        for ((name, value) in headers) {
            builder.header(name, value)
        }
        return builder
    }

    private fun ensureSuccess(status: Int, operation: String) {
        if (status !in 200..299) {
            throw HttpStatusException(status, operation)
        }
    }

    private class HttpStatusException(val statusCode: Int, operation: String) :
        IOException("$operation failed with HTTP $statusCode")

    companion object {
        private val META_TIMEOUT: Duration = Duration.ofSeconds(30)
        private val STREAM_TIMEOUT: Duration = Duration.ofSeconds(120)
    }
}

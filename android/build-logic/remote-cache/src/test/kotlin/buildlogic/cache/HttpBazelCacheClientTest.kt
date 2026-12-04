package buildlogic.cache

import com.sun.net.httpserver.HttpServer
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.net.InetSocketAddress
import java.util.concurrent.ConcurrentHashMap
import org.gradle.caching.BuildCacheEntryWriter
import org.gradle.caching.BuildCacheKey
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HttpBazelCacheClientTest {
    @Test
    fun storeLoadVerifyCorruptionAndSizeCap() {
        val cas = ConcurrentHashMap<String, ByteArray>()
        val ac = ConcurrentHashMap<String, ByteArray>()
        val seenAuth = ConcurrentHashMap.newKeySet<String>()

        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        server.createContext("/") { ex ->
            ex.requestHeaders.getFirst("x-test-token")?.let(seenAuth::add)
            val path = ex.requestURI.path
            val store = when {
                path.startsWith("/cas/") -> cas
                path.startsWith("/ac/") -> ac
                else -> null
            }
            if (store == null) {
                ex.sendResponseHeaders(404, -1)
                ex.close()
                return@createContext
            }
            val key = path.substringAfterLast('/')
            when (ex.requestMethod) {
                "HEAD" -> {
                    val code = if (store.containsKey(key)) 200 else 404
                    ex.sendResponseHeaders(code, -1)
                }

                "GET" -> {
                    val bytes = store[key]
                    if (bytes == null) {
                        ex.sendResponseHeaders(404, -1)
                    } else {
                        ex.sendResponseHeaders(200, bytes.size.toLong())
                        ex.responseBody.use { it.write(bytes) }
                    }
                }

                "PUT" -> {
                    val body = ex.requestBody.readAllBytes()
                    store[key] = body
                    ex.sendResponseHeaders(200, -1)
                }

                else -> ex.sendResponseHeaders(405, -1)
            }
            ex.close()
        }
        server.start()

        try {
            val endpoint = "http://127.0.0.1:${server.address.port}"
            val client = HttpBazelCacheClient(endpoint, mapOf("x-test-token" to "ok"))
            val service = RemoteBuildCacheService(client, endpoint, maxEntrySizeBytes = 1024L)
            service.use { svc ->
                val payload = "cached-task-archive-bytes".toByteArray(Charsets.UTF_8)
                val key = fakeKey("task-key-1")

                assertFalse(svc.load(key) { error("unexpected hit") })
                svc.store(key, fakeWriter(payload))

                val loaded = ByteArrayOutputStream()
                assertTrue(svc.load(key) { input -> input.copyTo(loaded) })
                assertArrayEquals(payload, loaded.toByteArray())
                assertEquals(setOf("ok"), seenAuth)

                // Oversize entry is skipped cleanly without uploading or throwing.
                val bigKey = fakeKey("task-key-big")
                svc.store(bigKey, fakeWriter(ByteArray(2048)))
                assertFalse(svc.load(bigKey) { error("oversize entry must not be stored") })

                // Corrupted CAS blob is rejected by SHA-256 verification and absorbed gracefully.
                val blobHash = ReapiWire.sha256Hex(payload)
                cas[blobHash] = "corrupted-bytes-of-other!".toByteArray(Charsets.UTF_8)
                assertFalse(svc.load(key) { error("corrupted blob must not reach reader") })
            }
        } finally {
            server.stop(0)
        }
    }

    private fun fakeWriter(bytes: ByteArray): BuildCacheEntryWriter =
        object : BuildCacheEntryWriter {
            override fun writeTo(output: OutputStream) {
                output.write(bytes)
            }

            override fun getInputStream(): InputStream = ByteArrayInputStream(bytes)

            override fun getSize(): Long = bytes.size.toLong()
        }

    private fun fakeKey(hash: String): BuildCacheKey = object : BuildCacheKey {
        override fun getHashCode(): String = hash
        override fun toByteArray(): ByteArray = hash.toByteArray(Charsets.UTF_8)
    }
}

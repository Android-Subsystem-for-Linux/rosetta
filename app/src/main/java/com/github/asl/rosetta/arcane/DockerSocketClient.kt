package com.github.asl.rosetta.arcane

import com.github.asl.foundation.uds.UnixAddress
import com.github.asl.foundation.uds.UnixSocketFactory
import java.io.InputStream
import java.net.Proxy
import kotlin.time.Duration.Companion.seconds
import okhttp3.ConnectionPool
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okio.BufferedSink
import okio.source

/** Docker Engine API client speaking HTTP over dockerd's filesystem Unix domain socket. */
class DockerSocketClient(socketPath: String, baseHttpClient: OkHttpClient) : AutoCloseable {
    data class Response(val code: Int, val body: String)

    // Keep an isolated ConnectionPool so close() evicts UDS sockets without disrupting HTTP peers.
    private val client = baseHttpClient.newBuilder()
        .proxy(Proxy.NO_PROXY)
        .connectionPool(ConnectionPool())
        .socketFactory(UnixSocketFactory(UnixAddress.ofFilesystem(socketPath)))
        .readTimeout(DEFAULT_TIMEOUT)
        .writeTimeout(DEFAULT_TIMEOUT)
        .build()

    // dockerd answers an image load only after it has unpacked the whole tar.
    private val streamClient = client.newBuilder()
        .readTimeout(STREAM_TIMEOUT)
        .writeTimeout(STREAM_TIMEOUT)
        .build()

    fun get(path: String): Response = execute(client, request(path).get())

    fun postJson(path: String, body: String = ""): Response =
        execute(client, request(path).post(body.toRequestBody(JSON)))

    fun postStream(
        path: String,
        contentType: String,
        contentLength: Long,
        stream: InputStream,
    ): Response {
        val body = object : RequestBody() {
            override fun contentType() = contentType.toMediaType()

            override fun contentLength() = contentLength

            // The stream can be read only once, so OkHttp must not replay it on a retry.
            override fun isOneShot() = true

            override fun writeTo(sink: BufferedSink) {
                sink.writeAll(stream.source())
            }
        }
        return execute(streamClient, request(path).post(body))
    }

    fun delete(path: String): Response = execute(client, request(path).delete())

    override fun close() {
        client.connectionPool.evictAll()
    }

    // The socket factory ignores the host; localhost keeps the URL within the cleartext policy.
    private fun request(path: String) = Request.Builder().url("http://localhost$path")

    private fun execute(client: OkHttpClient, request: Request.Builder): Response =
        client.newCall(request.build()).execute().use { Response(it.code, it.body.string()) }

    private companion object {
        val DEFAULT_TIMEOUT = 30.seconds
        val STREAM_TIMEOUT = 180.seconds
        val JSON = "application/json".toMediaType()
    }
}

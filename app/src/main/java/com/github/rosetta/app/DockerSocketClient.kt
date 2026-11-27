package com.github.rosetta.app

import android.net.LocalSocket
import android.net.LocalSocketAddress
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.EOFException
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream

/** Minimal HTTP/1.1 client speaking to dockerd over its filesystem Unix domain socket. */
class DockerSocketClient(private val socketPath: String) {
    data class Response(val code: Int, val body: String)

    fun get(path: String, timeoutMs: Int = DEFAULT_TIMEOUT_MS): Response =
        request("GET", path, null, null, -1L, timeoutMs)

    fun postJson(path: String, body: String = "", timeoutMs: Int = DEFAULT_TIMEOUT_MS): Response {
        val bytes = body.toByteArray(Charsets.UTF_8)
        return request(
            "POST",
            path,
            "application/json",
            bytes.inputStream(),
            bytes.size.toLong(),
            timeoutMs,
        )
    }

    fun postStream(
        path: String,
        contentType: String,
        contentLength: Long,
        stream: InputStream,
        timeoutMs: Int = STREAM_TIMEOUT_MS,
    ): Response = request("POST", path, contentType, stream, contentLength, timeoutMs)

    fun delete(path: String, timeoutMs: Int = DEFAULT_TIMEOUT_MS): Response =
        request("DELETE", path, null, null, -1L, timeoutMs)

    private fun request(
        method: String,
        path: String,
        contentType: String?,
        body: InputStream?,
        contentLength: Long,
        timeoutMs: Int,
    ): Response {
        val socket = LocalSocket(LocalSocket.SOCKET_STREAM)
        return try {
            socket.connect(
                LocalSocketAddress(socketPath, LocalSocketAddress.Namespace.FILESYSTEM),
            )
            socket.soTimeout = timeoutMs
            writeRequest(socket.outputStream, method, path, contentType, body, contentLength)
            readResponse(BufferedInputStream(socket.inputStream))
        } finally {
            runCatching { socket.close() }
        }
    }

    private fun writeRequest(
        out: OutputStream,
        method: String,
        path: String,
        contentType: String?,
        body: InputStream?,
        contentLength: Long,
    ) {
        val headers = StringBuilder()
            .append("$method $path HTTP/1.1\r\n")
            .append("Host: localhost\r\n")
            .append("Connection: close\r\n")
        if (contentType != null) headers.append("Content-Type: $contentType\r\n")
        when {
            body == null -> Unit
            contentLength >= 0L -> headers.append("Content-Length: $contentLength\r\n")
            else -> headers.append("Transfer-Encoding: chunked\r\n")
        }
        headers.append("\r\n")
        out.write(headers.toString().toByteArray(Charsets.US_ASCII))
        if (body != null) {
            if (contentLength >= 0L) {
                body.copyTo(out)
            } else {
                writeChunkedBody(out, body)
            }
        }
        out.flush()
    }

    private fun writeChunkedBody(out: OutputStream, body: InputStream) {
        val buffer = ByteArray(CHUNK_SIZE)
        while (true) {
            val read = body.read(buffer)
            if (read < 0) break
            if (read == 0) continue
            out.write("${read.toString(16)}\r\n".toByteArray(Charsets.US_ASCII))
            out.write(buffer, 0, read)
            out.write(CRLF)
        }
        out.write(END_CHUNK)
    }

    private fun readResponse(input: BufferedInputStream): Response {
        val statusLine = readLine(input)
            ?: throw IOException("Empty HTTP response from $socketPath")
        val parts = statusLine.split(' ', limit = 3)
        val code = parts.getOrNull(1)?.toIntOrNull()
            ?: throw IOException("Invalid HTTP status line from $socketPath: $statusLine")
        val headers = mutableMapOf<String, String>()
        while (true) {
            val line = readLine(input) ?: break
            if (line.isEmpty()) break
            val colon = line.indexOf(':')
            if (colon > 0) {
                headers[line.substring(0, colon).trim().lowercase()] =
                    line.substring(colon + 1).trim()
            }
        }
        val bodyBytes = when {
            code == 204 || code == 304 -> ByteArray(0)

            headers["transfer-encoding"]?.contains("chunked", ignoreCase = true) == true ->
                readChunkedBody(input)

            headers["content-length"] != null -> {
                val expected = headers.getValue("content-length").toInt()
                readExact(input, expected)
            }

            else -> input.readBytes()
        }
        return Response(code, bodyBytes.toString(Charsets.UTF_8))
    }

    private fun readChunkedBody(input: BufferedInputStream): ByteArray {
        val out = ByteArrayOutputStream()
        while (true) {
            val sizeLine = readLine(input)?.substringBefore(';')?.trim() ?: break
            if (sizeLine.isEmpty()) continue
            val chunkSize = sizeLine.toInt(16)
            if (chunkSize == 0) {
                while (true) {
                    val trailer = readLine(input) ?: break
                    if (trailer.isEmpty()) break
                }
                break
            }
            out.write(readExact(input, chunkSize))
            readLine(input)
        }
        return out.toByteArray()
    }

    private fun readExact(input: BufferedInputStream, length: Int): ByteArray {
        val result = ByteArray(length)
        var offset = 0
        while (offset < length) {
            val read = input.read(result, offset, length - offset)
            if (read < 0) throw EOFException("Unexpected EOF after $offset/$length bytes")
            offset += read
        }
        return result
    }

    private fun readLine(input: BufferedInputStream): String? {
        val out = ByteArrayOutputStream()
        while (true) {
            val byte = input.read()
            if (byte < 0) {
                return if (out.size() == 0) null else out.toString(Charsets.US_ASCII.name())
            }
            if (byte == '\n'.code) {
                val raw = out.toByteArray()
                val end = if (raw.isNotEmpty() && raw.last() == '\r'.code.toByte()) {
                    raw.size - 1
                } else {
                    raw.size
                }
                return String(raw, 0, end, Charsets.US_ASCII)
            }
            out.write(byte)
        }
    }

    private companion object {
        const val DEFAULT_TIMEOUT_MS = 30_000
        const val STREAM_TIMEOUT_MS = 180_000
        const val CHUNK_SIZE = 32_768
        val CRLF = "\r\n".toByteArray(Charsets.US_ASCII)
        val END_CHUNK = "0\r\n\r\n".toByteArray(Charsets.US_ASCII)
    }
}

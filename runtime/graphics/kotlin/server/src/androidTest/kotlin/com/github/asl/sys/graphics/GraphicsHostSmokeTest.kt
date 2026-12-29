package com.github.asl.sys.graphics

import android.graphics.SurfaceTexture
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.view.Surface
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.foundation.os.LibAndroid
import com.github.asl.sys.graphics.bindings.NativeDisplayConfig
import com.github.asl.sys.graphics.bindings.NativeGraphicsEvent
import com.github.asl.sys.graphics.bindings.NativeGraphicsSession
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class GraphicsHostSmokeTest {
    @Test
    fun hardwareAttachDetachKmsDisplayInfoAndAgentBridgeRoundtrip() = runBlocking {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val sockDir = File(context.cacheDir, "d-smoke-${System.nanoTime()}").apply { mkdirs() }
        val ready = CompletableDeferred<Unit>()
        val imeActive = CompletableDeferred<Int>()

        val session = NativeGraphicsSession.open(
            sockDir.absolutePath,
            NativeDisplayConfig(1080, 1920, 60_000, 2.0f, 70, 150),
            null,
        )
        val eventJob = launch(Dispatchers.Default) {
            while (true) {
                when (val event = session.nextGraphicsEvent() ?: break) {
                    is NativeGraphicsEvent.Ready -> {
                        if (event.ready) ready.complete(Unit)
                    }

                    is NativeGraphicsEvent.ImeState -> {
                        if (event.active) imeActive.complete(event.contentPurpose)
                    }

                    is NativeGraphicsEvent.KmsActive,
                    is NativeGraphicsEvent.SurfacePresented,
                    is NativeGraphicsEvent.Clipboard,
                    is NativeGraphicsEvent.IdleInhibit,
                    is NativeGraphicsEvent.ManualImeToggle,
                    is NativeGraphicsEvent.ImeInsetsReserved,
                    -> Unit
                }
            }
        }
        val texture = SurfaceTexture(0)
        try {
            withTimeout(5.seconds) { ready.await() }
            val gpu = session.gpuInfo()
            assertTrue("expected hardware GPU renderer, got '$gpu'", gpu.renderer.isNotEmpty())
            assertFalse(
                "expected hardware GPU, got software '${gpu.renderer}'",
                gpu.renderer.contains("swiftshader", ignoreCase = true),
            )

            // Verify ANativeWindow attach/detach x10 with resize.
            for (i in 0 until 10) {
                val width = if (i % 2 == 0) 640 else 800
                val height = if (i % 2 == 0) 480 else 600
                texture.setDefaultBufferSize(width, height)
                val surface = Surface(texture)
                try {
                    val nativeWin = LibAndroid.nativeWindowFromSurface(surface)
                    session.attachWindow(
                        nativeWin,
                        width,
                        height,
                        width,
                        height,
                        60_000,
                        1.0f,
                        70,
                        150,
                        false,
                    )
                } finally {
                    surface.release()
                }
                session.detachWindow()
            }

            // Attach decoupled external surface (1280x720) with 640x480 KMS mode.
            texture.setDefaultBufferSize(1280, 720)
            attachNewSurface(
                session = session,
                texture = texture,
                surfaceWidth = 1280,
                surfaceHeight = 720,
                kmsWidth = 640,
                kmsHeight = 480,
                isExternal = true,
            )

            val kmsSock = File(sockDir, "kms")
            val inputSock = File(sockDir, "input")
            val agentSock = File(File(sockDir, "s"), "agent")
            assertTrue("kms socket exists", kmsSock.exists())
            assertTrue("input socket exists", inputSock.exists())
            assertTrue("agent socket exists", agentSock.exists())

            // Verify KMS SEQPACKET GET_DISPLAY_INFO returns attached 640x480@60Hz.
            withContext(Dispatchers.IO) {
                LocalSocket(LocalSocket.SOCKET_SEQPACKET).use { client ->
                    client.connect(
                        LocalSocketAddress(
                            kmsSock.absolutePath,
                            LocalSocketAddress.Namespace.FILESYSTEM,
                        ),
                    )
                    client.soTimeout = 5_000
                    val req = ByteBuffer.allocate(16).order(ByteOrder.LITTLE_ENDIAN)
                    req.putInt(1) // KMS_OP_GET_DISPLAY_INFO
                    req.putInt(42) // req_id
                    req.putInt(0)
                    req.putInt(0)
                    client.outputStream.write(req.array())

                    val rspBuf = ByteArray(1024)
                    val n = client.inputStream.read(rspBuf)
                    assertTrue("expected display info reply, got $n bytes", n >= 48)
                    val rsp = ByteBuffer.wrap(rspBuf, 0, n).order(ByteOrder.LITTLE_ENDIAN)
                    assertEquals(1, rsp.int) // op
                    assertEquals(42, rsp.int) // req_id
                    assertEquals(0, rsp.int) // flags / status
                    val payloadLen = rsp.int
                    assertTrue("payloadLen=$payloadLen", payloadLen >= 32)
                    assertEquals(640, rsp.int)
                    assertEquals(480, rsp.int)
                    assertEquals(60_000, rsp.int)

                    // Hot-reconfigure KMS mode in place without tearing down the attached surface.
                    session.configureDisplay(800, 600, 120_000, 1.5f, 300, 200)
                    val evN = client.inputStream.read(rspBuf)
                    assertTrue("expected display changed event, got $evN bytes", evN >= 48)
                    val ev = ByteBuffer.wrap(rspBuf, 0, evN).order(ByteOrder.LITTLE_ENDIAN)
                    assertEquals(101, ev.int) // KMS_EVENT_DISPLAY_CHANGED
                    assertEquals(0, ev.int) // req_id
                    assertEquals(0, ev.int) // flags
                    assertTrue("payloadLen >= 32", ev.int >= 32)
                    assertEquals(800, ev.int)
                    assertEquals(600, ev.int)
                    assertEquals(120_000, ev.int)
                }

                // Verify AgentBridge P2P D-Bus (dev.asl.GraphicsAgent1) delivers ReportImeState.
                LocalSocket(LocalSocket.SOCKET_STREAM).use { agent ->
                    agent.connect(
                        LocalSocketAddress(
                            agentSock.absolutePath,
                            LocalSocketAddress.Namespace.FILESYSTEM,
                        ),
                    )
                    agent.soTimeout = 5_000
                    sendP2pDbusReportImeState(agent, contentPurpose = 3)
                }
            }

            assertEquals(3, withTimeout(5.seconds) { imeActive.await() })
        } finally {
            withContext(NonCancellable) {
                session.detachWindow()
                session.shutdown()
                eventJob.cancelAndJoin()
            }
            session.close()
            texture.release()
            sockDir.deleteRecursively()
        }
    }

    private fun sendP2pDbusReportImeState(socket: LocalSocket, contentPurpose: Int) {
        val out = socket.outputStream
        val input = socket.inputStream
        out.write("\u0000AUTH ANONYMOUS 61736c\r\n".toByteArray(Charsets.US_ASCII))
        out.flush()

        fun readSaslLine(): String {
            val sb = StringBuilder()
            while (true) {
                val ch = input.read()
                assertTrue("unexpected EOF during D-Bus SASL handshake", ch >= 0)
                sb.append(ch.toChar())
                if (sb.endsWith("\r\n")) return sb.toString()
            }
        }
        var line = readSaslLine()
        if (line == "DATA\r\n") {
            out.write("DATA\r\n".toByteArray(Charsets.US_ASCII))
            out.flush()
            line = readSaslLine()
        }
        assertTrue("expected D-Bus SASL OK, got '$line'", line.startsWith("OK "))
        out.write("BEGIN\r\n".toByteArray(Charsets.US_ASCII))
        out.flush()

        val body = ByteBuffer.allocate(52).order(ByteOrder.LITTLE_ENDIAN).apply {
            putInt(1) // active = true
            putInt(0) // align to 8 bytes for f64
            putDouble(0.0) // cursor_x
            putDouble(0.0) // cursor_y
            putDouble(0.0) // cursor_w
            putDouble(0.0) // cursor_h
            putInt(contentPurpose)
            putInt(0) // content_hint
            putInt(0) // has_cursor_rect = false
        }.array()

        val fields = ByteBuffer.allocate(256).order(ByteOrder.LITTLE_ENDIAN)

        fun alignFields(n: Int) {
            while (fields.position() % n != 0) fields.put(0)
        }

        fun putFieldString(code: Int, sigChar: Char, value: String) {
            alignFields(8)
            fields.put(code.toByte())
            fields.put(1)
            fields.put(sigChar.code.toByte())
            fields.put(0)
            val bytes = value.toByteArray(Charsets.UTF_8)
            if (sigChar == 'g') {
                fields.put(bytes.size.toByte())
            } else {
                alignFields(4)
                fields.putInt(bytes.size)
            }
            fields.put(bytes)
            fields.put(0)
        }
        putFieldString(1, 'o', "/dev/asl/GraphicsAgent")
        putFieldString(2, 's', "dev.asl.GraphicsAgent1")
        putFieldString(3, 's', "ReportImeState")
        putFieldString(8, 'g', "bdddduub")

        val fieldsLen = fields.position()
        val headerUnpadded = 16 + fieldsLen
        val headerPad = (8 - headerUnpadded % 8) % 8
        val msg = ByteBuffer.allocate(headerUnpadded + headerPad + body.size)
            .order(ByteOrder.LITTLE_ENDIAN)
            .apply {
                put('l'.code.toByte()) // little-endian
                put(1) // METHOD_CALL
                put(0) // flags
                put(1) // protocol version
                putInt(body.size)
                putInt(1) // serial
                putInt(fieldsLen)
                put(fields.array(), 0, fieldsLen)
                repeat(headerPad) { put(0) }
                put(body)
            }
            .array()
        out.write(msg)
        out.flush()
        // Wait for the D-Bus METHOD_RETURN header (16 bytes) before closing the socket.
        val replyHdr = ByteArray(16)
        var read = 0
        while (read < replyHdr.size) {
            val n = input.read(replyHdr, read, replyHdr.size - read)
            assertTrue("unexpected EOF waiting for ReportImeState reply", n > 0)
            read += n
        }
        assertEquals("expected METHOD_RETURN (2)", 2, replyHdr[1].toInt())
    }

    private suspend fun attachNewSurface(
        session: NativeGraphicsSession,
        texture: SurfaceTexture,
        surfaceWidth: Int,
        surfaceHeight: Int,
        kmsWidth: Int,
        kmsHeight: Int,
        isExternal: Boolean,
    ) {
        val surface = Surface(texture)
        try {
            val nativeWin = LibAndroid.nativeWindowFromSurface(surface)
            session.attachWindow(
                nativeWin,
                surfaceWidth,
                surfaceHeight,
                kmsWidth,
                kmsHeight,
                60_000,
                1.0f,
                70,
                150,
                isExternal,
            )
        } finally {
            surface.release()
        }
    }
}

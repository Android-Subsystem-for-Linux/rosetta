package com.github.asl.sys.display

import android.graphics.SurfaceTexture
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.view.Surface
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.compat.jna.LibAndroid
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
class DisplayHostSmokeTest {
    @Test
    fun hardwareAttachDetachKmsDisplayInfoAndAgentBridgeRoundtrip() = runBlocking {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val sockDir = File(context.cacheDir, "d-smoke-${System.nanoTime()}").apply { mkdirs() }
        val ready = CompletableDeferred<Unit>()
        val imeActive = CompletableDeferred<Int>()

        val session = NativeDisplaySession.open(
            sockDir.absolutePath,
            NativeDisplayConfig(1080, 1920, 60_000, 2.0f, 70, 150),
            null,
        )
        val eventJob = launch(Dispatchers.Default) {
            while (true) {
                when (val event = session.nextDisplayEvent() ?: break) {
                    is NativeDisplayEvent.Ready -> {
                        if (event.ready) ready.complete(Unit)
                    }

                    is NativeDisplayEvent.ImeState -> {
                        if (event.active) imeActive.complete(event.contentPurpose)
                    }

                    else -> Unit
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
                    session.attachWindow(nativeWin, width, height, 60_000, 1.0f, 70, 150)
                } finally {
                    surface.release()
                }
                session.detachWindow()
            }

            texture.setDefaultBufferSize(640, 480)
            attachNewSurface(session, texture, 640, 480)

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
                }

                // Verify AgentBridge protobuf stream delivers ImeState to NativeDisplayEvent.
                LocalSocket(LocalSocket.SOCKET_STREAM).use { agent ->
                    agent.connect(
                        LocalSocketAddress(
                            agentSock.absolutePath,
                            LocalSocketAddress.Namespace.FILESYSTEM,
                        ),
                    )
                    // GuestToHost { ime_state (field 1, len-delimited): ImeState { active=true (0x08 0x01), content_purpose=3 (0x30 0x03) } }
                    val proto = byteArrayOf(0x0a, 0x04, 0x08, 0x01, 0x30, 0x03)
                    val frame = ByteBuffer.allocate(4 + proto.size).order(ByteOrder.LITTLE_ENDIAN)
                    frame.putInt(proto.size)
                    frame.put(proto)
                    agent.outputStream.write(frame.array())
                    agent.outputStream.flush()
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

    private suspend fun attachNewSurface(
        session: NativeDisplaySession,
        texture: SurfaceTexture,
        width: Int,
        height: Int,
    ) {
        val surface = Surface(texture)
        try {
            val nativeWin = LibAndroid.nativeWindowFromSurface(surface)
            session.attachWindow(nativeWin, width, height, 60_000, 1.0f, 70, 150)
        } finally {
            surface.release()
        }
    }
}

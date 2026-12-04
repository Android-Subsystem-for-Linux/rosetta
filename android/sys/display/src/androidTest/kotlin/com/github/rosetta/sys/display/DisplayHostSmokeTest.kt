package com.github.rosetta.sys.display

import android.graphics.SurfaceTexture
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.view.Surface
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.display.BlendMode
import com.github.rosetta.proto.display.ClientHello
import com.github.rosetta.proto.display.ComposeLayer
import com.github.rosetta.proto.display.ComposeMode
import com.github.rosetta.proto.display.GuestMessage
import com.github.rosetta.proto.display.HostMessage
import com.github.rosetta.proto.display.PresentScene
import com.github.rosetta.proto.display.ShmBufferCreate
import com.github.rosetta.proto.display.ShmBufferDestroy
import com.github.rosetta.proto.display.ShmBufferUpdate
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class DisplayHostSmokeTest {
    @Test
    fun hardwareAttachDetachMemfdAndVsyncPresentRoundtrip() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val sockDir = File(context.cacheDir, "display-smoke-${System.nanoTime()}").apply {
            mkdirs()
        }
        val connectedLatch = CountDownLatch(1)
        val callbacks = object : DisplayCallbacks {
            override fun onConnected(connected: Boolean) {
                if (connected) connectedLatch.countDown()
            }

            override fun onClipboard(mimeType: String, data: ByteArray) = Unit

            override fun onPointerLock(locked: Boolean) = Unit

            override fun onImeState(
                active: Boolean,
                cursorX: Int,
                cursorY: Int,
                width: Int,
                height: Int,
            ) = Unit
        }

        val session = NativeDisplaySession.open(sockDir.absolutePath, callbacks)
        val texture = SurfaceTexture(0)
        try {
            val gpu = session.gpuInfo()
            assertTrue("expected hardware GPU renderer, got '$gpu'", gpu.renderer.isNotEmpty())
            assertFalse(
                "expected hardware GPU, got software '${gpu.renderer}'",
                gpu.renderer.contains("swiftshader", ignoreCase = true),
            )

            // Verify ANativeWindow attach/detach x10 with resize (guards EGLConfig and sInitialized).
            for (i in 0 until 10) {
                val width = if (i % 2 == 0) 640 else 800
                val height = if (i % 2 == 0) 480 else 600
                texture.setDefaultBufferSize(width, height)
                val surface = Surface(texture)
                try {
                    val nativeWin = DisplayRole.nativeWindowFromSurface(surface)
                    session.attachWindow(nativeWin, width, height, 60_000, 1.0f)
                } finally {
                    surface.release()
                }
                session.detachWindow()
            }

            // Keep an attached Surface for control-plane + memfd + CompositorGl + VSYNC FrameDone.
            texture.setDefaultBufferSize(640, 480)
            val activeSurface = Surface(texture)
            try {
                val nativeWin = DisplayRole.nativeWindowFromSurface(activeSurface)
                session.attachWindow(nativeWin, 640, 480, 60_000, 1.0f)
            } finally {
                activeSurface.release()
            }

            LocalSocket(LocalSocket.SOCKET_SEQPACKET).use { client ->
                client.connect(
                    LocalSocketAddress(
                        File(sockDir, "control").absolutePath,
                        LocalSocketAddress.Namespace.FILESYSTEM,
                    ),
                )
                client.soTimeout = 5_000
                assertTrue("control onConnected", connectedLatch.await(5, TimeUnit.SECONDS))

                // 1. Handshake
                sendGuest(
                    client,
                    GuestMessage.newBuilder()
                        .setHello(ClientHello.newBuilder().setProtocolVersion(1))
                        .build(),
                )
                val helloMsg = recvHost(client)
                assertEquals(HostMessage.PayloadCase.HELLO, helloMsg.payloadCase)
                assertEquals(640, helloMsg.hello.width)
                assertEquals(480, helloMsg.hello.height)

                val visMsg = recvHost(client)
                assertEquals(HostMessage.PayloadCase.VISIBILITY, visMsg.payloadCase)
                assertTrue(visMsg.visibility.visible)

                // 2. Host-allocated shared memfd 2D buffer (ARGB8888, 64x64)
                val fourccArgb8888 =
                    'A'.code or ('R'.code shl 8) or ('2'.code shl 16) or ('4'.code shl 24)
                sendGuest(
                    client,
                    GuestMessage.newBuilder()
                        .setShmCreate(
                            ShmBufferCreate.newBuilder()
                                .setBufferId(1)
                                .setWidth(64)
                                .setHeight(64)
                                .setDrmFourcc(fourccArgb8888)
                                .setStride(64 * 4)
                                .setSize((64 * 64 * 4).toLong()),
                        )
                        .build(),
                )
                val createdMsg = recvHost(client)
                assertEquals(HostMessage.PayloadCase.SHM_CREATED, createdMsg.payloadCase)
                assertTrue(createdMsg.shmCreated.ok)
                val cbHandle = createdMsg.shmCreated.cbHandle
                assertTrue("valid ColorBuffer handle", cbHandle > 0)

                val fds = client.ancillaryFileDescriptors
                assertNotNull("expected SCM_RIGHTS memfd", fds)
                assertEquals(1, fds!!.size)
                FileOutputStream(fds[0]).use { out ->
                    out.write(ByteArray(64 * 64 * 4) { 0x7f.toByte() })
                }

                // 3. Upload dirty rect and present 2-layer scene (solid background + 2D layer)
                sendGuest(
                    client,
                    GuestMessage.newBuilder()
                        .setShmUpdate(
                            ShmBufferUpdate.newBuilder()
                                .setBufferId(1)
                                .setX(0)
                                .setY(0)
                                .setWidth(64)
                                .setHeight(64)
                                .setOffset(0)
                                .setStride(64 * 4)
                                .setDrmFourcc(fourccArgb8888),
                        )
                        .build(),
                )
                sendGuest(
                    client,
                    GuestMessage.newBuilder()
                        .setPresent(
                            PresentScene.newBuilder()
                                .setFrameSeq(101)
                                .addLayers(
                                    ComposeLayer.newBuilder()
                                        .setComposeMode(ComposeMode.COMPOSE_MODE_SOLID_COLOR)
                                        .setDstRight(640)
                                        .setDstBottom(480)
                                        .setSrcRight(1.0f)
                                        .setSrcBottom(1.0f)
                                        .setBlendMode(BlendMode.BLEND_MODE_NONE)
                                        .setAlpha(1.0f)
                                        .setColorRgba(0x18181BFF),
                                )
                                .addLayers(
                                    ComposeLayer.newBuilder()
                                        .setCbHandle(cbHandle)
                                        .setComposeMode(ComposeMode.COMPOSE_MODE_DEVICE)
                                        .setDstLeft(32)
                                        .setDstTop(32)
                                        .setDstRight(96)
                                        .setDstBottom(96)
                                        .setSrcRight(64.0f)
                                        .setSrcBottom(64.0f)
                                        .setBlendMode(BlendMode.BLEND_MODE_PREMULTIPLIED)
                                        .setAlpha(1.0f),
                                ),
                        )
                        .build(),
                )
                val doneMsg = recvHost(client)
                assertEquals(HostMessage.PayloadCase.FRAME_DONE, doneMsg.payloadCase)
                assertEquals(101L, doneMsg.frameDone.frameSeq)
                assertTrue("vsync timestamp > 0", doneMsg.frameDone.vsyncTimeNs > 0L)

                // 4. Clean buffer destruction
                sendGuest(
                    client,
                    GuestMessage.newBuilder()
                        .setShmDestroy(ShmBufferDestroy.newBuilder().setBufferId(1))
                        .build(),
                )
            }
        } finally {
            session.detachWindow()
            session.shutdown()
            session.close()
            texture.release()
            sockDir.deleteRecursively()
        }
    }

    private fun sendGuest(socket: LocalSocket, msg: GuestMessage) {
        val bytes = msg.toByteArray()
        socket.outputStream.write(bytes)
    }

    private fun recvHost(socket: LocalSocket): HostMessage {
        val buf = ByteArray(64 * 1024)
        val n = socket.inputStream.read(buf)
        assertTrue("expected host packet, got $n", n > 0)
        return HostMessage.parseFrom(buf.copyOf(n))
    }
}

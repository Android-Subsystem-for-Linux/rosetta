package com.github.rosetta.sys.display

import android.graphics.SurfaceTexture
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.os.ParcelFileDescriptor
import android.view.Surface
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.DataInputStream
import java.io.File
import java.io.FileDescriptor
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.StandardCharsets
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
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
    fun hardwareAttachDetachWaylandShmAndResumeRedrawRoundtrip() = runBlocking {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val sockDir = File(context.cacheDir, "d-smoke-${System.nanoTime()}").apply { mkdirs() }
        val ready = CompletableDeferred<Unit>()
        val mapped = CompletableDeferred<Unit>()
        val unmapped = CompletableDeferred<Unit>()
        val activeWindows = AtomicInteger(0)

        val session = NativeDisplaySession.open(
            sockDir.absolutePath,
            emptyList(),
            emptyList(),
            null,
        )
        val eventJob = launch(Dispatchers.Default) {
            while (true) {
                when (val event = session.nextDisplayEvent() ?: break) {
                    is NativeDisplayEvent.Ready -> {
                        if (event.ready) ready.complete(Unit)
                    }

                    is NativeDisplayEvent.ActiveWindows -> {
                        activeWindows.set(event.count)
                        if (event.count > 0) mapped.complete(Unit)
                        if (event.count == 0 && mapped.isCompleted) unmapped.complete(Unit)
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

            // Verify ANativeWindow attach/detach x10 with resize (guards EGLConfig and sInitialized).
            for (i in 0 until 10) {
                val width = if (i % 2 == 0) 640 else 800
                val height = if (i % 2 == 0) 480 else 600
                texture.setDefaultBufferSize(width, height)
                val surface = Surface(texture)
                try {
                    val nativeWin = DisplayRole.nativeWindowFromSurface(surface)
                    session.attachWindow(nativeWin, width, height, 60_000, 1.0f, 70, 150)
                } finally {
                    surface.release()
                }
                session.detachWindow()
            }

            // Attach a live Surface for Wayland wl_shm + xdg_toplevel + VSYNC presentation.
            texture.setDefaultBufferSize(640, 480)
            attachNewSurface(session, texture, 640, 480)

            val waylandSock = File(File(sockDir, "s"), "wayland-0")
            assertTrue("wayland-0 socket exists", waylandSock.exists())

            withContext(Dispatchers.IO) {
                LocalSocket(LocalSocket.SOCKET_STREAM).use { client ->
                    client.connect(
                        LocalSocketAddress(
                            waylandSock.absolutePath,
                            LocalSocketAddress.Namespace.FILESYSTEM,
                        ),
                    )
                    client.soTimeout = 5_000
                    runWaylandShmSmoke(client, sockDir, session, texture, mapped)
                }
            }

            withTimeout(5.seconds) { unmapped.await() }
            assertEquals(0, activeWindows.get())
        } finally {
            session.detachWindow()
            session.shutdown()
            eventJob.cancelAndJoin()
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
            val nativeWin = DisplayRole.nativeWindowFromSurface(surface)
            session.attachWindow(nativeWin, width, height, 60_000, 1.0f, 70, 150)
        } finally {
            surface.release()
        }
    }

    private suspend fun runWaylandShmSmoke(
        client: LocalSocket,
        workDir: File,
        session: NativeDisplaySession,
        texture: SurfaceTexture,
        mapped: CompletableDeferred<Unit>,
    ) {
        val input = DataInputStream(client.inputStream)
        val globals = mutableMapOf<String, Pair<Int, Int>>()

        // 1. wl_display(1).get_registry(id=2) + wl_display(1).sync(cb=3)
        sendMsg(client, objId = 1, opcode = 1, intArrayOf(2))
        sendMsg(client, objId = 1, opcode = 0, intArrayOf(3))
        drainUntilCallbackDone(input, callbackId = 3) { objId, opcode, payload ->
            if (objId == 2 && opcode == 0) {
                val name = payload.int
                val iface = readWlString(payload)
                val version = payload.int
                globals[iface] = name to version
            }
        }

        val compGlobal = requireNotNull(globals["wl_compositor"]) { "missing wl_compositor" }
        val shmGlobal = requireNotNull(globals["wl_shm"]) { "missing wl_shm" }
        val wmGlobal = requireNotNull(globals["xdg_wm_base"]) { "missing xdg_wm_base" }
        assertTrue("expected wl_output global", globals.containsKey("wl_output"))

        // 2. Bind wl_compositor(4), wl_shm(5), xdg_wm_base(6)
        sendBind(client, 2, compGlobal.first, "wl_compositor", 4, 4)
        sendBind(client, 2, shmGlobal.first, "wl_shm", 1, 5)
        sendBind(client, 2, wmGlobal.first, "xdg_wm_base", 1, 6)

        // 3. Create wl_surface(7) -> xdg_surface(8) -> xdg_toplevel(9) + initial empty commit
        sendMsg(client, objId = 4, opcode = 0, intArrayOf(7))
        sendMsg(client, objId = 6, opcode = 2, intArrayOf(8, 7))
        sendMsg(client, objId = 8, opcode = 1, intArrayOf(9))
        sendMsg(client, objId = 7, opcode = 6, intArrayOf())
        sendMsg(client, objId = 1, opcode = 0, intArrayOf(10))

        var configureSerial = -1
        drainUntilCallbackDone(input, callbackId = 10) { objId, opcode, payload ->
            if (objId == 8 && opcode == 0) {
                configureSerial = payload.int
            }
        }
        assertTrue("received xdg_surface.configure", configureSerial >= 0)
        // xdg_surface(8).ack_configure(serial)
        sendMsg(client, objId = 8, opcode = 4, intArrayOf(configureSerial))

        // 4. Create 64x64 XRGB8888 wl_shm_pool(11) + wl_buffer(12) + attach/damage/frame/commit
        val width = 64
        val height = 64
        val stride = width * 4
        val poolSize = stride * height
        val shmFile = File(workDir, "shm-smoke.bin")
        RandomAccessFile(shmFile, "rw").use { raf ->
            raf.write(ByteArray(poolSize) { 0x60.toByte() })
        }
        val pfd = ParcelFileDescriptor.open(shmFile, ParcelFileDescriptor.MODE_READ_WRITE)
        try {
            sendMsgWithFd(
                client,
                objId = 5,
                opcode = 0,
                args = intArrayOf(11, poolSize),
                fd = pfd.fileDescriptor,
            )
        } finally {
            pfd.close()
        }
        // wl_shm_pool(11).create_buffer(id=12, off=0, w=64, h=64, stride=256, fmt=XRGB8888(1))
        sendMsg(client, objId = 11, opcode = 0, intArrayOf(12, 0, width, height, stride, 1))
        // wl_surface(7).attach(12, 0, 0) + damage_buffer(0, 0, 64, 64) + frame(13) + commit
        sendMsg(client, objId = 7, opcode = 1, intArrayOf(12, 0, 0))
        sendMsg(client, objId = 7, opcode = 9, intArrayOf(0, 0, width, height))
        sendMsg(client, objId = 7, opcode = 3, intArrayOf(13))
        sendMsg(client, objId = 7, opcode = 6, intArrayOf())

        var bufferReleased = false
        drainUntilCallbackDone(input, callbackId = 13) { objId, opcode, _ ->
            if (objId == 12 && opcode == 0) {
                bufferReleased = true
            }
        }
        assertTrue("2D wl_shm wl_buffer.release received", bufferReleased)
        withTimeout(5.seconds) { mapped.await() }

        // 5. Simulate background detach -> resume re-attach and verify frame callback still completes
        session.detachWindow()
        attachNewSurface(session, texture, 640, 480)
        sendMsg(client, objId = 7, opcode = 3, intArrayOf(14))
        sendMsg(client, objId = 7, opcode = 6, intArrayOf())
        drainUntilCallbackDone(input, callbackId = 14) { _, _, _ -> }
    }

    private fun sendBind(
        socket: LocalSocket,
        registryId: Int,
        name: Int,
        iface: String,
        ver: Int,
        newId: Int,
    ) {
        val strBytes = iface.toByteArray(StandardCharsets.UTF_8)
        val lenWithNul = strBytes.size + 1
        val padded = (lenWithNul + 3) and 3.inv()
        val msgSize = 8 + 4 + 4 + padded + 4 + 4
        val buf = ByteBuffer.allocate(msgSize).order(ByteOrder.LITTLE_ENDIAN)
        buf.putInt(registryId)
        buf.putInt((msgSize shl 16) or 0)
        buf.putInt(name)
        buf.putInt(lenWithNul)
        buf.put(strBytes)
        buf.put(0)
        repeat(padded - lenWithNul) { buf.put(0) }
        buf.putInt(ver)
        buf.putInt(newId)
        socket.outputStream.write(buf.array())
    }

    private fun sendMsg(socket: LocalSocket, objId: Int, opcode: Int, args: IntArray) {
        val msgSize = 8 + args.size * 4
        val buf = ByteBuffer.allocate(msgSize).order(ByteOrder.LITTLE_ENDIAN)
        buf.putInt(objId)
        buf.putInt((msgSize shl 16) or (opcode and 0xffff))
        for (a in args) buf.putInt(a)
        socket.outputStream.write(buf.array())
    }

    private fun sendMsgWithFd(
        socket: LocalSocket,
        objId: Int,
        opcode: Int,
        args: IntArray,
        fd: FileDescriptor,
    ) {
        socket.setFileDescriptorsForSend(arrayOf(fd))
        sendMsg(socket, objId, opcode, args)
        socket.setFileDescriptorsForSend(null)
    }

    private fun drainUntilCallbackDone(
        input: DataInputStream,
        callbackId: Int,
        onEvent: (objId: Int, opcode: Int, payload: ByteBuffer) -> Unit,
    ) {
        val header = ByteArray(8)
        while (true) {
            input.readFully(header)
            val hdr = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
            val objId = hdr.int
            val sizeAndOp = hdr.int
            val opcode = sizeAndOp and 0xffff
            val size = sizeAndOp ushr 16
            val payloadBytes = ByteArray((size - 8).coerceAtLeast(0))
            if (payloadBytes.isNotEmpty()) {
                input.readFully(payloadBytes)
            }
            val payload = ByteBuffer.wrap(payloadBytes).order(ByteOrder.LITTLE_ENDIAN)
            if (objId == callbackId && opcode == 0) {
                return
            }
            onEvent(objId, opcode, payload)
        }
    }

    private fun readWlString(buf: ByteBuffer): String {
        val len = buf.int
        val padded = (len + 3) and 3.inv()
        val bytes = ByteArray(padded)
        buf.get(bytes)
        val textLen = (len - 1).coerceAtLeast(0)
        return String(bytes, 0, textLen, StandardCharsets.UTF_8)
    }
}

package com.github.rosetta.app

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.net.LocalServerSocket
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.processes.IContainer
import com.github.rosetta.processes.ISupervisor
import com.github.rosetta.processes.SupervisorService
import com.github.rosetta.processes.parcel.ContainerInfo
import com.github.rosetta.processes.parcel.ContainerParams
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.Pointer
import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** Native host fixtures use the target app's UID and SELinux domain. */
class UpstreamHostFixtureTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private lateinit var supervisor: ISupervisor
    private var connection: ServiceConnection? = null

    @Before fun bindSupervisor() {
        val ready = CountDownLatch(1)
        val conn = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                supervisor = ISupervisor.Stub.asInterface(binder)
                ready.countDown()
            }
            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        assertTrue(
            context.bindService(
                Intent(context, SupervisorService::class.java),
                conn,
                Context.BIND_AUTO_CREATE,
            ),
        )
        connection = conn
        assertTrue("supervisor binding", ready.await(30, TimeUnit.SECONDS))
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(30)
        while (true) {
            try {
                supervisor.listContainers()
                break
            } catch (error: IllegalStateException) {
                if (error.message != "supervisor 未就绪" || System.nanoTime() >= deadline) throw error
                Thread.sleep(20)
            }
        }
    }

    @After fun unbindSupervisor() {
        connection?.let(context::unbindService)
    }

    @Test fun connectExternal() {
        val cases = buildList {
            for (kind in listOf("Echo", "NonListening")) {
                for (index in 0..3) {
                    add("StreamSeqpacket/GoferStreamSeqpacketTest.$kind/$index")
                }
            }
            for (index in 0..1) add("Dgram/GoferDgramTest.Null/$index")
        }
        cases.forEach { name ->
            SocketFixture(File(context.cacheDir, "uf/uds")).use { fixture ->
                val spec = baseSpec("connect_external_test", name)
                spec.getJSONObject("annotations").put("dev.gvisor.flag.host-uds", "open")
                spec.getJSONObject("process").getJSONArray("env")
                    .put(
                        "TEST_UDS_TREE=/tmp/sockets",
                    ).put("TEST_UDS_ATTACH_TREE=/tmp/sockets-attach")
                spec.getJSONArray("mounts").put(bind("/tmp/sockets", fixture.root))
                for ((protocol, entry) in listOf(
                    "stream" to "echo",
                    "stream" to "nonlistening",
                    "seqpacket" to "echo",
                    "seqpacket" to "nonlistening",
                    "dgram" to "null",
                )) {
                    spec.getJSONArray("mounts").put(
                        bind(
                            "/tmp/sockets-attach/$protocol/$entry",
                            File(fixture.root, "$protocol/$entry"),
                        ),
                    )
                }
                runGuest(spec, "connect-${cases.indexOf(name)}")
            }
        }
    }

    private interface LibC : Library {
        fun posix_openpt(flags: Int): Int
        fun fcntl(fd: Int, command: Int, value: Int): Int
        fun grantpt(fd: Int): Int
        fun unlockpt(fd: Int): Int
        fun ptsname(fd: Int): Pointer?
    }

    @Test fun hostPty() {
        val libc = Native.load("c", LibC::class.java)
        val raw = libc.posix_openpt(
            OsConstants.O_RDWR or OsConstants.O_NOCTTY,
        )
        assertTrue("posix_openpt errno=${Native.getLastError()}", raw >= 0)
        ParcelFileDescriptor.adoptFd(raw).use { master ->
            assertEquals(
                0,
                libc.fcntl(master.fd, OsConstants.F_SETFD, OsConstants.FD_CLOEXEC),
            )
            assertEquals("grantpt", 0, libc.grantpt(master.fd))
            assertEquals("unlockpt", 0, libc.unlockpt(master.fd))
            val path = requireNotNull(libc.ptsname(master.fd)).getString(0)
            ParcelFileDescriptor.open(
                File(path),
                ParcelFileDescriptor.MODE_READ_WRITE,
            ).use { replica ->
                val spec = baseSpec("host_pty_test")
                // The upstream ELF discovers the FD from this environment variable.
                // Existing start(stdio) passes the same native replica FD at stdin.
                spec.getJSONObject("process").getJSONArray("env").put("TEST_HOST_PTY_FD=0")
                runGuest(spec, "host-pty", replica)
            }
        }
    }

    private fun baseSpec(target: String, filter: String? = null): JSONObject {
        val spec = JSONObject(File(context.filesDir, "upstream-fixture-config.json").readText())
        if (!spec.has("annotations")) spec.put("annotations", JSONObject())
        val args = JSONArray().put("/bin/$target")
        filter?.let { args.put("--gtest_filter=$it") }
        spec.getJSONObject("process").put("args", args)
        return spec
    }

    private fun bind(destination: String, source: File): JSONObject = JSONObject()
        .put("destination", destination).put("type", "bind").put("source", source.absolutePath)

    private fun runGuest(spec: JSONObject, name: String, input: ParcelFileDescriptor? = null) {
        val output = ParcelFileDescriptor.createPipe()
        val error = ParcelFileDescriptor.createPipe()
        val outText = StringBuilder()
        val errText = StringBuilder()
        val closing = AtomicBoolean(false)
        val readerError = AtomicReference<IOException?>()
        val readers = listOf(output[0] to outText, error[0] to errText).map { (fd, text) ->
            thread(isDaemon = true) {
                try {
                    ParcelFileDescriptor.AutoCloseInputStream(
                        fd,
                    ).bufferedReader().useLines { lines ->
                        lines.forEach { text.append(it).append('\n') }
                    }
                } catch (error: IOException) {
                    if (!closing.get()) readerError.set(error)
                }
            }
        }
        var container: IContainer? = null
        var result = -1
        try {
            container =
                supervisor.createContainer(
                    ContainerParams("fixture-${UUID.randomUUID()}", spec.toString()),
                )
            val stdin =
                input?.dup()
                    ?: ParcelFileDescriptor.open(
                        File("/dev/null"),
                        ParcelFileDescriptor.MODE_READ_ONLY,
                    )
            stdin.use { container.start(arrayOf(it, output[1], error[1])) }
            output[1].close()
            error[1].close()
            result = awaitGuestExit(container)
        } finally {
            container?.let {
                if (result == -1) runCatching { it.signal(9, true) }
                runCatching { it.delete() }
            }
            output[1].close()
            error[1].close()
            readers.forEach { it.join(5000) }
            closing.set(true)
            output[0].close()
            error[0].close()
            readers.forEach { it.join(1000) }
            File(
                context.filesDir,
                "upstream-fixture-$name.log",
            ).writeText(outText.toString() + errText)
        }
        readerError.get()?.let { throw it }
        assertEquals(outText.toString() + errText, 0, result)
    }

    private fun awaitGuestExit(container: IContainer): Int {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(600)
        while (System.nanoTime() < deadline) {
            val state = container.state()
            if (state.state == ContainerInfo.STATE_STOPPED) return state.exitCode
            Thread.sleep(20)
        }
        return -1
    }

    private class SocketFixture(val root: File) : AutoCloseable {
        private val sockets = CopyOnWriteArrayList<LocalSocket>()
        private val servers = mutableListOf<LocalServerSocket>()
        private val threads = mutableListOf<Thread>()

        init {
            check(!root.exists()) { "fixture already exists: $root" }
            for ((name, kind) in listOf(
                "stream" to LocalSocket.SOCKET_STREAM,
                "seqpacket" to LocalSocket.SOCKET_SEQPACKET,
            )) {
                File(root, name).mkdirs()
                bound(File(root, "$name/nonlistening"), kind)
                val socket = bound(File(root, "$name/echo"), kind)
                val server = LocalServerSocket(Os.dup(socket.fileDescriptor))
                servers += server
                threads += thread(isDaemon = true) {
                    runCatching {
                        val peer = server.accept()
                        sockets += peer
                        val data = ByteArray(4096)
                        while (true) {
                            val n = peer.inputStream.read(data)
                            if (n <= 0) break
                            peer.outputStream.write(data, 0, n)
                        }
                    }
                }
            }
            File(root, "dgram").mkdirs()
            val datagram = bound(File(root, "dgram/null"), LocalSocket.SOCKET_DGRAM)
            threads += thread(isDaemon = true) {
                runCatching { datagram.inputStream.read(ByteArray(512)) }
            }
        }

        private fun bound(path: File, kind: Int): LocalSocket {
            val socket = LocalSocket(kind)
            sockets += socket
            socket.bind(
                LocalSocketAddress(path.absolutePath, LocalSocketAddress.Namespace.FILESYSTEM),
            )
            return socket
        }

        override fun close() {
            sockets.forEach { runCatching { it.shutdownInput() } }
            servers.forEach { runCatching { it.close() } }
            sockets.forEach { runCatching { it.close() } }
            threads.forEach { it.join(1000) }
            root.deleteRecursively()
        }
    }
}

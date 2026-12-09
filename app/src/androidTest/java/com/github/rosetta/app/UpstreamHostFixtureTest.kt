package com.github.rosetta.app

import android.net.LocalServerSocket
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.hosted.ExecOverrides
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.sys.core.IExecSession
import com.github.rosetta.sys.core.ISentry
import com.github.rosetta.sys.core.SentryRole
import com.github.rosetta.sys.core.parcel.Envelope
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.WorkerRequest
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.Pointer
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import org.junit.Assert.assertTrue
import org.junit.Test

/** Host helpers run in the target App's UID and SELinux domain, before CLI tests. */
class UpstreamHostFixtureTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val outputRoot = File(context.filesDir, "upstream-fixtures")

    @Test fun externalFixtures() = runBlocking(Dispatchers.IO) {
        UpstreamGuest.withSupervisor(context) { guest ->
            val supported =
                listOf(
                    "host_pty_test",
                    "connect_external_test",
                    "bind_external_test",
                    "pipe_external_test",
                )
            val arguments = InstrumentationRegistry.getArguments()
            val targets = arguments.getString("targets")?.split(',') ?: supported
            require(targets.isNotEmpty() && targets.all { it in supported })
            val failures = targets.filter { target ->
                !UpstreamTarget(
                    context,
                    guest,
                    target,
                    requireNotNull(arguments.getString("jobs")).toInt(),
                )
                    .run { spec, cases, output, deadline ->
                        runCase(guest, target, spec, cases, output, deadline)
                    }
            }
            assertTrue(
                "Failed targets: $failures; raw evidence: ${outputRoot.absolutePath}",
                failures.isEmpty(),
            )
        }
    }

    @Test fun rejectedStdioCallsReleaseDescriptors() = runBlocking(Dispatchers.IO) {
        UpstreamGuest.withSupervisor(context) { guest ->
            // A Sentry that was never initialized rejects stdio calls after receiving the FDs.
            val arguments = SentryRole.Arguments(
                "stdio-rejected-${UUID.randomUUID()}",
                Json.encodeToString(baseSpec("connect_external_test")),
            )
            val spawned = AsyncReply.await(guest.supervisor) {
                spawn(
                    WorkerRequest(SentryRole.Factory().key, arguments, arguments.containerId),
                    it,
                )
            }
            val container = ISentry.Stub.asInterface(spawned.endpoint)
            try {
                rejectStdio(container)
            } finally {
                AsyncReply.await(guest.supervisor) { stopWorker(spawned.id, it) }
            }
        }
    }

    private suspend fun rejectStdio(container: ISentry) {
        for (operation in listOf("start", "exec")) {
            val directory = File(outputRoot, "stdio-rejected/$operation").also { it.mkdirs() }
            coroutineScope {
                val output = UpstreamGuest.Output(directory, this)
                try {
                    ParcelFileDescriptor.open(
                        File("/dev/null"),
                        ParcelFileDescriptor.MODE_READ_ONLY,
                    ).use { input ->
                        val stdio = arrayOf(input, output.stdout[1], output.stderr[1])
                        val error = runCatching {
                            if (operation == "start") {
                                AsyncReply.awaitUnit(container) { start(stdio, it) }
                            } else {
                                val command = ExecOverrides.newBuilder().addArgv("/bin/true")
                                val request = ExecRequest.newBuilder()
                                    .setOverrides(command)
                                    .build()
                                AsyncReply.await(container, IExecSession.Stub::asInterface) {
                                    exec("", Envelope.of(request), stdio, it)
                                }
                            }
                        }.exceptionOrNull()
                        assertTrue(
                            "Expected IllegalStateException for $operation, got $error",
                            error is IllegalStateException,
                        )
                    }
                } finally {
                    output.finish(System.nanoTime() + 5.seconds.inWholeNanoseconds)
                }
            }
        }
    }

    private suspend fun runCase(
        guest: UpstreamGuest,
        target: String,
        spec: OciSpec,
        cases: List<String>,
        directory: File,
        deadline: Long,
    ): UpstreamRunReport {
        var result: UpstreamGuest.Result? = null
        var fixtureError: String? = null
        try {
            createFixture(target).use { fixture ->
                val configured = fixture.configure(spec)
                result =
                    guest.run(Json.encodeToString(configured), directory, deadline, fixture.input)
                fixture.verify(cases, deadline)
            }
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            fixtureError = error.stackTraceToString()
        }
        val report = result?.report(directory.name) ?: UpstreamRunReport(directory.name, 1)
        return report.copy(
            rc = if (fixtureError == null) report.rc else 1,
            processRc = report.rc.takeIf { fixtureError != null },
            fixtureError = fixtureError,
        )
    }

    private fun baseSpec(target: String): OciSpec {
        val spec = UpstreamInput.read(context, target).spec
        return spec.copy(process = spec.process.copy(args = listOf("/bin/$target")))
    }

    private fun createFixture(target: String): HostFixture {
        // 不放在 cacheDir:存储将满时系统随时回收缓存目录,会在容器启动前删掉夹具。
        // "files" 与 "cache" 等长,UDS 路径仍在 108 字节限制内。
        val root = File(context.filesDir, "uf/${UUID.randomUUID().toString().take(8)}")
        val fixture = when (target) {
            "host_pty_test" -> PtyFixture(root)
            "connect_external_test" -> SocketFixture(root, false)
            "bind_external_test" -> SocketFixture(root, true)
            "pipe_external_test" -> FifoFixture(root)
            else -> error("unknown fixture $target")
        }
        try {
            fixture.initialize()
            return fixture
        } catch (error: Exception) {
            runCatching { fixture.close() }.onFailure(error::addSuppressed)
            throw error
        }
    }

    private abstract class HostFixture(protected val root: File) : AutoCloseable {
        protected val closing = AtomicBoolean(false)
        private val resources = CopyOnWriteArrayList<Closeable>()
        private val helpers = mutableListOf<Thread>()
        private val failure = AtomicReference<Exception?>()
        open val input: ParcelFileDescriptor? = null

        init {
            check(root.mkdirs()) { "fixture directory: $root" }
        }

        abstract fun configure(spec: OciSpec): OciSpec

        abstract fun initialize()

        protected fun <T : Closeable> own(resource: T): T {
            resources += resource
            if (closing.get()) resource.close()
            return resource
        }

        protected fun helper(action: () -> Unit) {
            helpers += thread(isDaemon = true) {
                try {
                    action()
                } catch (error: Exception) {
                    if (!closing.get()) failure.compareAndSet(null, error)
                }
            }
        }

        open fun verify(cases: List<String>, deadline: Long) {
            failure.get()?.let { throw it }
        }

        override fun close() {
            closing.set(true)
            resources.forEach { resource ->
                // close alone does not wake another thread's blocking socket I/O.
                when (resource) {
                    is LocalSocket -> {
                        runCatching { resource.shutdownInput() }.onFailure {}
                        runCatching { resource.shutdownOutput() }.onFailure {}
                    }
                }
            }
            resources.forEach { resource ->
                runCatching { resource.close() }.onFailure { error ->
                    if (error is Exception) failure.compareAndSet(null, error)
                }
            }
            helpers.forEach { it.join(1000) }
            check(helpers.none { it.isAlive }) { "host helper did not stop" }
            check(root.deleteRecursively()) { "fixture removal: $root" }
            failure.get()?.let { throw it }
        }
    }

    private class SocketFixture(root: File, private val connector: Boolean) : HostFixture(root) {
        override fun initialize() {
            for ((name, kind) in listOf(
                "stream" to LocalSocket.SOCKET_STREAM,
                "seqpacket" to LocalSocket.SOCKET_SEQPACKET,
            )) {
                check(File(root, name).mkdir())
                if (connector) {
                    for (entry in listOf("created-in-sandbox", "created-in-sandbox-epoll")) {
                        helper { connect(File(root, "$name/$entry"), kind) }
                    }
                } else {
                    bound(File(root, "$name/nonlistening"), kind)
                    // Upstream connects to stream/echo-group through a supplementary group (0660).
                    for (entry in listOfNotNull("echo", "echo-group".takeIf { name == "stream" })) {
                        val path = File(root, "$name/$entry")
                        val socket = bound(path, kind)
                        if (entry == "echo-group") Os.chmod(path.absolutePath, "660".toInt(8))
                        val server = LocalServerSocket(Os.dup(socket.fileDescriptor))
                        own(
                            Closeable {
                                runCatching {
                                    Os.shutdown(server.fileDescriptor, OsConstants.SHUT_RDWR)
                                }.onFailure {}
                                server.close()
                            },
                        )
                        helper {
                            while (!closing.get()) echo(own(server.accept()))
                        }
                    }
                }
            }
            if (!connector) {
                check(File(root, "dgram").mkdir())
                val socket = bound(File(root, "dgram/null"), LocalSocket.SOCKET_DGRAM)
                helper { while (!closing.get()) socket.inputStream.read(ByteArray(512)) }
            }
        }

        private fun bound(path: File, kind: Int): LocalSocket = own(LocalSocket(kind)).also {
            it.bind(LocalSocketAddress(path.absolutePath, LocalSocketAddress.Namespace.FILESYSTEM))
        }

        private fun echo(socket: LocalSocket) {
            val data = ByteArray(4096)
            while (!closing.get()) {
                val count = socket.inputStream.read(data)
                if (count < 0) break
                socket.outputStream.write(data, 0, count)
            }
        }

        private fun connect(path: File, kind: Int) {
            while (!closing.get()) {
                val socket = LocalSocket(kind)
                try {
                    socket.connect(
                        LocalSocketAddress(
                            path.absolutePath,
                            LocalSocketAddress.Namespace.FILESYSTEM,
                        ),
                    )
                } catch (_: IOException) {
                    socket.close()
                    Thread.sleep(10)
                    continue
                }
                echo(own(socket))
                return
            }
        }

        override fun configure(spec: OciSpec): OciSpec {
            val env = if (connector) {
                listOf("TEST_CONNECTOR_TREE=/tmp/connectors")
            } else {
                listOf("TEST_UDS_TREE=/tmp/sockets", "TEST_UDS_ATTACH_TREE=/tmp/sockets-attach")
            }
            val mounts = if (connector) {
                listOf(OciSpec.Mount("/tmp/connectors", "bind", root.absolutePath))
            } else {
                listOf(OciSpec.Mount("/tmp/sockets", "bind", root.absolutePath)) + listOf(
                    "stream/echo",
                    "stream/echo-group",
                    "stream/nonlistening",
                    "seqpacket/echo",
                    "seqpacket/nonlistening",
                    "dgram/null",
                ).map { entry ->
                    OciSpec.Mount(
                        "/tmp/sockets-attach/$entry",
                        "bind",
                        File(root, entry).absolutePath,
                    )
                }
            }
            return spec.copy(
                annotations = spec.annotations +
                    ("dev.gvisor.flag.host-uds" to if (connector) "create" else "open"),
                process = spec.process.copy(env = spec.process.env + env),
                mounts = spec.mounts + mounts,
            )
        }
    }

    private class FifoFixture(root: File) : HostFixture(root) {
        private val transferred = CountDownLatch(1)

        override fun initialize() {
            val libc = Native.load("c", LibC::class.java)
            for (name in listOf("in", "out")) {
                val path = File(root, name)
                Os.mkfifo(path.absolutePath, 0x180)
                val raw = Os.open(
                    path.absolutePath,
                    OsConstants.O_RDWR or OsConstants.O_NONBLOCK,
                    0,
                )
                val fd = try {
                    own(ParcelFileDescriptor.dup(raw)).also {
                        check(libc.fcntl(it.fd, OsConstants.F_SETFD, OsConstants.FD_CLOEXEC) == 0)
                    }
                } finally {
                    Os.close(raw)
                }
                helper { transfer(fd, name == "in") }
            }
        }

        private fun transfer(fd: ParcelFileDescriptor, write: Boolean) {
            val poll = StructPollfd().apply {
                this.fd = fd.fileDescriptor
                events = (if (write) OsConstants.POLLOUT else OsConstants.POLLIN).toShort()
            }
            val buffer = ByteArray(1024)
            var position = 0
            while (!closing.get() && position < 1024 * 1024) {
                if (Os.poll(arrayOf(poll), 100) == 0) continue
                if (write) {
                    buffer.indices.forEach { buffer[it] = (position + it).toByte() }
                    position += Os.write(fd.fileDescriptor, buffer, 0, buffer.size)
                } else {
                    val count = Os.read(fd.fileDescriptor, buffer, 0, buffer.size)
                    repeat(count) {
                        check(buffer[it] == (position + it).toByte()) {
                            "FIFO byte mismatch at ${position + it}"
                        }
                    }
                    position += count
                }
            }
            if (!write && position == 1024 * 1024) transferred.countDown()
        }

        override fun configure(spec: OciSpec): OciSpec = spec.copy(
            annotations = spec.annotations + ("dev.gvisor.flag.host-fifo" to "open"),
            process = spec.process.copy(
                env = spec.process.env +
                    listOf("TEST_FIFO_TREE=/tmp/fifos", "TEST_FIFO_ATTACH_TREE=/tmp/fifos-attach"),
            ),
            mounts = spec.mounts + OciSpec.Mount("/tmp/fifos", "bind", root.absolutePath) +
                listOf("in", "out").map { name ->
                    OciSpec.Mount("/tmp/fifos-attach/$name", "bind", File(root, name).absolutePath)
                },
        )

        override fun verify(cases: List<String>, deadline: Long) {
            if (cases.any { it.contains(".Write/") }) {
                val remaining = (deadline - System.nanoTime()).coerceAtLeast(0)
                check(
                    transferred.await(
                        remaining.coerceAtMost(TimeUnit.SECONDS.toNanos(1)),
                        TimeUnit.NANOSECONDS,
                    ),
                ) {
                    "host FIFO reader did not verify the complete 1MiB stream"
                }
            }
            super.verify(cases, deadline)
        }
    }

    private interface LibC : Library {
        fun posix_openpt(flags: Int): Int

        fun fcntl(fd: Int, command: Int, value: Int): Int

        fun grantpt(fd: Int): Int

        fun unlockpt(fd: Int): Int

        fun ptsname(fd: Int): Pointer?
    }

    private class PtyFixture(root: File) : HostFixture(root) {
        override lateinit var input: ParcelFileDescriptor
            private set

        override fun initialize() {
            val libc = Native.load("c", LibC::class.java)
            val raw = libc.posix_openpt(OsConstants.O_RDWR or OsConstants.O_NOCTTY)
            check(raw >= 0) { "posix_openpt errno=${Native.getLastError()}" }
            val master = own(ParcelFileDescriptor.adoptFd(raw))
            check(libc.fcntl(master.fd, OsConstants.F_SETFD, OsConstants.FD_CLOEXEC) == 0)
            check(libc.grantpt(master.fd) == 0) { "grantpt errno=${Native.getLastError()}" }
            check(libc.unlockpt(master.fd) == 0) { "unlockpt errno=${Native.getLastError()}" }
            val path = requireNotNull(libc.ptsname(master.fd)).getString(0)
            input = own(ParcelFileDescriptor.open(File(path), ParcelFileDescriptor.MODE_READ_WRITE))
        }

        override fun configure(spec: OciSpec): OciSpec = spec.copy(
            process = spec.process.copy(env = spec.process.env + "TEST_HOST_PTY_FD=0"),
        )
    }
}

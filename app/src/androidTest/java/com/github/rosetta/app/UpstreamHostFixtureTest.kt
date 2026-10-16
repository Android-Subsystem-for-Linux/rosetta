package com.github.rosetta.app

import android.net.LocalServerSocket
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.workers.parcel.ContainerParams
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
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertThrows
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
                !runTarget(guest, target, arguments.getString("gtestFilter"))
            }
            assertTrue(
                "Failed targets: $failures; raw evidence: ${outputRoot.absolutePath}",
                failures.isEmpty(),
            )
        }
    }

    @Test fun rejectedStdioCallsReleaseDescriptors() = runBlocking(Dispatchers.IO) {
        UpstreamGuest.withSupervisor(context) { guest ->
            val container = guest.supervisor.createContainer(
                ContainerParams(
                    "stdio-rejected-${UUID.randomUUID()}",
                    baseSpec("connect_external_test").toString(),
                ),
            )
            container.delete()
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
                            assertThrows(IllegalStateException::class.java) {
                                if (operation == "start") {
                                    container.start(stdio)
                                } else {
                                    container.exec(arrayOf("/bin/true"), stdio)
                                }
                            }
                        }
                    } finally {
                        output.finish(System.nanoTime() + 5.seconds.inWholeNanoseconds)
                    }
                }
            }
        }
    }

    private suspend fun runTarget(guest: UpstreamGuest, target: String, filter: String?): Boolean {
        val started = System.nanoTime()
        val deadline = started + TimeUnit.SECONDS.toNanos(600)
        val directory = File(outputRoot, target).also { it.mkdirs() }
        val expected = mutableListOf<String>()
        val completed = mutableSetOf<String>()
        val failed = mutableSetOf<String>()
        val runs = JSONArray()
        var failure: String? = null
        var rc = 0
        try {
            val listing = baseSpec(target, filter)
            listing.getJSONObject("process").getJSONArray("args").put("--gtest_list_tests")
            val listed = guest.run(listing, File(directory, "list"), deadline)
            check(listed.rc == 0) { "enumeration rc=${listed.rc}: ${listed.error}" }
            expected += UpstreamGuest.parseCases(listed.text)
            check(expected.isNotEmpty()) { "no active GTest cases" }
            val groups = if (target == "host_pty_test") listOf(expected) else expected.map(::listOf)
            for ((index, cases) in groups.withIndex()) {
                if (System.nanoTime() >= deadline) {
                    rc = 124
                    break
                }
                val run = runCase(guest, target, cases, File(directory, "case-$index"), deadline)
                completed += run.completed
                failed += run.failedCases
                if (run.failed ||
                    run.completed != cases.toSet()
                ) {
                    rc = if (run.rc == 124) 124 else 1
                }
                runs.put(
                    JSONObject().put("cases", JSONArray(cases))
                        .put("completed", JSONArray(run.completed.toList()))
                        .put("failed", JSONArray(run.failedCases.toList()))
                        .put(
                            "rc",
                            run.rc,
                        ).put("guest_error", run.guestError).put("fixture_error", run.fixtureError),
                )
            }
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            rc = 1
            failure = error.stackTraceToString()
        }
        val missing = expected.toSet() - completed
        if (missing.isNotEmpty() && rc == 0) rc = 1
        if (System.nanoTime() > deadline) rc = 124
        val report = JSONObject().put("target", target).put("rc", rc)
            .put("elapsed_seconds", (System.nanoTime() - started) / 1e9)
            .put("expected", JSONArray(expected)).put("completed", JSONArray(completed.toList()))
            .put("failed", JSONArray(failed.toList()))
            .put("missing", JSONArray(missing.toList())).put("runs", runs).put("error", failure)
        File(directory, "result.json").writeText(report.toString(2))
        return rc == 0
    }

    private data class CaseResult(
        val rc: Int,
        val completed: Set<String>,
        val failedCases: Set<String>,
        val guestError: String?,
        val fixtureError: String?,
    ) {
        val failed get() = rc != 0 || failedCases.isNotEmpty() || fixtureError != null
    }

    private suspend fun runCase(
        guest: UpstreamGuest,
        target: String,
        cases: List<String>,
        directory: File,
        deadline: Long,
    ): CaseResult {
        val spec = baseSpec(target, cases.joinToString(":"))
        var result: UpstreamGuest.Result? = null
        var fixtureError: String? = null
        try {
            createFixture(target).use { fixture ->
                fixture.configure(spec)
                result = guest.run(spec, directory, deadline, fixture.input)
                fixture.verify(cases, deadline)
            }
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            fixtureError = error.stackTraceToString()
        }
        return CaseResult(
            result?.rc ?: 1,
            result?.completed?.toSet().orEmpty(),
            result?.failed?.toSet().orEmpty(),
            result?.error,
            fixtureError,
        )
    }

    private fun baseSpec(target: String, filter: String? = null): JSONObject {
        val spec = JSONObject(File(context.filesDir, "upstream-inputs/$target.json").readText())
        if (!spec.has("annotations")) spec.put("annotations", JSONObject())
        val args = JSONArray().put("/bin/$target")
        filter?.let { args.put("--gtest_filter=$it") }
        spec.getJSONObject("process").put("args", args)
        return spec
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

        abstract fun configure(spec: JSONObject)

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

        protected fun mount(spec: JSONObject, destination: String, source: File) {
            spec.getJSONArray("mounts").put(
                JSONObject().put(
                    "destination",
                    destination,
                ).put("type", "bind").put("source", source.absolutePath),
            )
        }

        protected fun environment(spec: JSONObject, value: String) {
            spec.getJSONObject("process").getJSONArray("env").put(value)
        }

        override fun close() {
            closing.set(true)
            resources.forEach { resource ->
                // close alone does not wake another thread's blocking socket I/O.
                when (resource) {
                    is LocalSocket -> {
                        runCatching { resource.shutdownInput() }
                        runCatching { resource.shutdownOutput() }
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
                    val socket = bound(File(root, "$name/echo"), kind)
                    val server = LocalServerSocket(Os.dup(socket.fileDescriptor))
                    own(
                        Closeable {
                            runCatching {
                                Os.shutdown(server.fileDescriptor, OsConstants.SHUT_RDWR)
                            }
                            server.close()
                        },
                    )
                    helper {
                        while (!closing.get()) echo(own(server.accept()))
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

        override fun configure(spec: JSONObject) {
            spec.getJSONObject(
                "annotations",
            ).put("dev.gvisor.flag.host-uds", if (connector) "create" else "open")
            if (connector) {
                environment(spec, "TEST_CONNECTOR_TREE=/tmp/connectors")
                mount(spec, "/tmp/connectors", root)
            } else {
                environment(spec, "TEST_UDS_TREE=/tmp/sockets")
                environment(spec, "TEST_UDS_ATTACH_TREE=/tmp/sockets-attach")
                mount(spec, "/tmp/sockets", root)
                for (entry in listOf(
                    "stream/echo",
                    "stream/nonlistening",
                    "seqpacket/echo",
                    "seqpacket/nonlistening",
                    "dgram/null",
                )) {
                    mount(spec, "/tmp/sockets-attach/$entry", File(root, entry))
                }
            }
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

        override fun configure(spec: JSONObject) {
            spec.getJSONObject("annotations").put("dev.gvisor.flag.host-fifo", "open")
            environment(spec, "TEST_FIFO_TREE=/tmp/fifos")
            environment(spec, "TEST_FIFO_ATTACH_TREE=/tmp/fifos-attach")
            mount(spec, "/tmp/fifos", root)
            for (name in listOf(
                "in",
                "out",
            )) {
                mount(spec, "/tmp/fifos-attach/$name", File(root, name))
            }
        }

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

        override fun configure(spec: JSONObject) {
            environment(spec, "TEST_HOST_PTY_FD=0")
        }
    }
}

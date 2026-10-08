package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.processes.HostPlatform
import com.github.rosetta.processes.IContainer
import com.github.rosetta.processes.IExecSessionListener
import com.github.rosetta.processes.RosettaDatabase
import com.github.rosetta.processes.SandboxManager
import com.github.rosetta.processes.SandboxServiceGroup
import com.github.rosetta.processes.SupervisorCoordinator
import com.github.rosetta.processes.SystemManager
import com.github.rosetta.processes.parcel.ContainerInfo
import com.github.rosetta.processes.parcel.ContainerParams
import com.github.rosetta.processes.parcel.ExecutorUsage
import com.github.rosetta.processes.parcel.SandboxId
import com.github.rosetta.processes.parcel.SandboxLaunch
import com.github.rosetta.processes.parcel.SystemId
import java.io.File
import java.util.UUID
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Full reservation pressure with actual active/idle executors, not 512 live processes. */
class ExecutorPressureTest {
    @Test fun reservationPressureRetiresOnlyIdleAndKeepsPoolUsable() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture()
        try {
            val first = fixture.start()
            fixture.exec(first)
            val owner = requireNotNull(fixture.call { first.state().sentryId })
            fixture.awaitIdle(owner)
            val before = fixture.coordinator.listSandboxes().filter { it.ownerSentryId == owner }
            val active = before.single { it.usage == ExecutorUsage.ACTIVE }
            val idle = before.single { it.usage == ExecutorUsage.IDLE }
            fixture.fillReservations(owner)

            val second = fixture.start()
            val secondOwner = requireNotNull(fixture.call { second.state().sentryId })
            val after = fixture.coordinator.listSandboxes()
            assertNull(fixture.database.sandboxes().get(idle.id))
            assertEquals(ExecutorUsage.ACTIVE, after.single { it.id == active.id }.usage)
            val replacement = after.single {
                it.ownerSentryId == secondOwner && it.usage == ExecutorUsage.ACTIVE
            }
            assertFalse(replacement.id == idle.id)
            assertEquals(idle.component, replacement.component)
            assertEquals(ContainerInfo.STATE_RUNNING, fixture.call { first.state().state })
            fixture.call { first.pause() }
            fixture.call { first.resume() }

            fixture.delete(second)
            fixture.exec(first)
            fixture.awaitIdle(owner)
            assertEquals(
                ExecutorUsage.ACTIVE,
                fixture.coordinator.listSandboxes().single { it.id == active.id }.usage,
            )
        } finally {
            fixture.close()
        }
    }

    private class Fixture {
        private val app = InstrumentationRegistry.getInstrumentation().targetContext
        private val directory = File(app.cacheDir, "executor-pressure-" + UUID.randomUUID()).apply {
            mkdirs()
        }
        private val context = DatabaseContext(app, directory)
        val database = RosettaDatabase.open(context)
        private val systems = SystemManager(context, database)
        private val sandboxes = SandboxManager(context, database)
        private val platform = HostPlatform(context, sandboxes)
        val coordinator = SupervisorCoordinator(context, systems, sandboxes, database, platform)
        private val containers = mutableListOf<IContainer>()
        private val reservations = mutableListOf<Pair<SandboxId, String>>()

        suspend fun start(): IContainer {
            val root = File(app.filesDir, "upstream-rootfs-arm64")
            check(File(root, "bin/busybox").isFile) { "Prepare the upstream ARM64 rootfs first" }
            val process = JSONObject()
                .put("args", JSONArray(listOf("/bin/busybox", "sleep", "300")))
                .put("env", JSONArray(listOf("TEST_TMPDIR=/tmp")))
                .put("cwd", "/")
            val mounts = JSONArray()
            for ((path, type) in listOf(
                "/proc" to "proc",
                "/tmp" to "tmpfs",
                "/dev" to "devtmpfs",
            )) {
                mounts.put(JSONObject().put("destination", path).put("type", type))
            }
            val spec = JSONObject().put("ociVersion", "1.0.2").put("process", process)
                .put("root", JSONObject().put("path", root.absolutePath)).put("mounts", mounts)
            val container = coordinator.createContainer(
                ContainerParams("pressure-" + UUID.randomUUID(), spec.toString()),
            )
            containers.add(container)
            call {
                ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)
                    .use { fd -> container.start(arrayOf(fd, fd, fd)) }
            }
            assertEquals(ContainerInfo.STATE_RUNNING, call { container.state().state })
            return container
        }

        suspend fun exec(container: IContainer) {
            val session = call {
                ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)
                    .use { fd ->
                        container.exec(arrayOf("/bin/busybox", "true"), arrayOf(fd, fd, fd))
                    }
            }
            val exited = CompletableDeferred<Int>()
            call {
                session.addListener(object : IExecSessionListener.Stub() {
                    override fun onExit(code: Int) {
                        exited.complete(code)
                    }
                })
            }
            assertEquals(0, withTimeout(TEST_TIMEOUT_MS) { exited.await() })
        }

        suspend fun awaitIdle(owner: SystemId) = withTimeout(TEST_TIMEOUT_MS) {
            while (coordinator.listSandboxes().none {
                    it.ownerSentryId == owner && it.usage == ExecutorUsage.IDLE
                }
            ) {
                delay(POLL_MS)
            }
        }

        suspend fun fillReservations(owner: SystemId) {
            val occupied = database.sandboxes().all().mapNotNull { it.component }.toSet()
            database.transaction {
                for (index in 0 until SandboxServiceGroup.Count) {
                    val component = SandboxServiceGroup.of(index).name
                    if (component in occupied) continue
                    val id = SandboxId(UUID.randomUUID().toString())
                    database.sandboxes().createExecutor(
                        SandboxLaunch.Executor(id, owner, NATIVE_THREADS),
                        component,
                    )
                    reservations.add(id to component)
                }
            }
            assertEquals(SandboxServiceGroup.Count, database.sandboxes().all().size)
        }

        suspend fun delete(container: IContainer) {
            call { container.delete() }
            containers.remove(container)
        }

        suspend fun <T> call(action: () -> T): T {
            val completion = CompletableDeferred<T>()
            Thread {
                try {
                    completion.complete(action())
                } catch (failure: Exception) {
                    completion.completeExceptionally(failure)
                }
            }.start()
            return withTimeout(TEST_TIMEOUT_MS) { completion.await() }
        }

        suspend fun close() {
            try {
                // Only test-created, unlaunched reservations are removed directly.
                database.transaction {
                    for ((id, component) in reservations) {
                        if (database.sandboxes().get(id) == null) continue
                        assertEquals(1, database.sandboxes().dead(id, component))
                        database.sandboxes().retire(id)
                    }
                }
                containers.toList().asReversed().forEach { delete(it) }
                assertTrue(database.sandboxes().all().isEmpty())
                assertTrue(database.systems().all().isEmpty())
            } finally {
                platform.close()
                sandboxes.close()
                systems.close()
                coordinator.close()
                directory.deleteRecursively()
            }
        }
    }

    private class DatabaseContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        override fun getApplicationContext(): Context = this
        override fun getDataDir(): File = directory
        override fun getCacheDir(): File = File(directory, "cache").apply { mkdirs() }
        override fun getDatabasePath(name: String): File = File(directory, "databases").apply {
            mkdirs()
        }.resolve(name)
    }

    private companion object {
        const val TEST_TIMEOUT_MS = 30_000L
        const val POLL_MS = 20L
        const val NATIVE_THREADS = 2
    }
}

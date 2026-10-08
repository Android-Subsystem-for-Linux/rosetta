package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.database.sqlite.SQLiteConstraintException
import android.database.sqlite.SQLiteDatabase
import android.system.Os
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.processes.MemoryFiles
import com.github.rosetta.processes.RosettaDatabase
import com.github.rosetta.processes.SandboxManager
import com.github.rosetta.processes.parcel.ContainerInfo
import com.github.rosetta.processes.parcel.ProcessState
import com.github.rosetta.processes.parcel.SandboxId
import com.github.rosetta.processes.parcel.SandboxLaunch
import com.github.rosetta.processes.parcel.SystemId
import com.github.rosetta.processes.parcel.SystemLaunch
import java.io.File
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/** Exercises the real framework SQLite engine, including API26 and reopening. */
class ProcessDatabaseTest {
    private class DatabaseContext(base: Context, val directory: File) : ContextWrapper(base) {
        override fun getApplicationContext(): Context = this
        override fun getDatabasePath(name: String): File = File(directory, name)
        override fun getCacheDir(): File = File(directory, "cache").apply { mkdirs() }
    }

    @Test fun probeIsAnEphemeralSandboxWithoutContainer() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "probe-db-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        val database = RosettaDatabase.open(context)
        val manager = SandboxManager(app, database)
        val launch = SandboxLaunch.Probe(
            SandboxId(UUID.randomUUID().toString()),
            UUID.randomUUID().toString(),
        )
        try {
            manager.reserveProbe(launch)
            val target = manager.launchProbe(launch)
            MemoryFiles(context).createProbeFile().use { fd ->
                assertEquals(0L, Os.fstat(fd.fileDescriptor).st_nlink)
                Os.ftruncate(fd.fileDescriptor, 4096)
                val bytes = byteArrayOf(0x4d, 0)
                assertEquals(2, Os.pwrite(fd.fileDescriptor, bytes, 0, 2, 0))
                assertEquals(0, target.testSharedFile(fd))
                assertEquals(2, Os.pread(fd.fileDescriptor, bytes, 0, 2, 0))
                assertEquals(0xa7.toByte(), bytes[1])
                assertTrue(database.containers().all().isEmpty())
                assertTrue(database.systems().all().isEmpty())
                manager.stopProbe(launch.id)
                val deadline = System.nanoTime() + 10_000_000_000L
                while (database.sandboxes().get(launch.id) != null &&
                    System.nanoTime() < deadline
                ) {
                    Thread.sleep(10)
                }
                assertFalse(target.asBinder().isBinderAlive)
                assertNull(database.sandboxes().get(launch.id))
                assertNull(database.sandboxes().probe(launch.id))
            }
        } finally {
            manager.stopProbe(launch.id)
            manager.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test fun ownershipRollbackAndComponentLifetimeSurviveReopen() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "process-db-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        var database = RosettaDatabase.open(context)
        val owner = SystemId(UUID.randomUUID().toString())
        val gofer = SystemId(UUID.randomUUID().toString())
        val executor = SandboxId(UUID.randomUUID().toString())
        try {
            database.transaction {
                database.containers().insert(RosettaDatabase.ContainerRow("test", "{}"))
                database.systems().createSentry(SystemLaunch.Sentry(owner, "test", "{}"), "system0")
                database.systems().createGofer(SystemLaunch.Gofer(gofer, owner), "system1")
                database.sandboxes().createExecutor(
                    SandboxLaunch.Executor(executor, owner, 2),
                    "sandbox0",
                )
            }
            assertSingleGoferAndExecutorOwner(database, owner, gofer)
            val probe = assertComponentReservation(database, executor)

            database.close()
            seedExternalTables(context)
            database = RosettaDatabase.open(context)
            assertEquals(owner, database.systems().containerSentry("test")?.id)
            assertEquals(ProcessState.DEAD, database.sandboxes().get(executor)?.state)
            assertEquals(
                probe.id,
                database.sandboxes().all().single {
                    it.component == "sandbox0"
                }.id,
            )
            SQLiteDatabase.openDatabase(
                context.getDatabasePath("rosetta.db").path,
                null,
                SQLiteDatabase.OPEN_READONLY,
            ).use { sqlite ->
                for (table in listOf("native_cache_objects", "file_inodes", "file_xattrs")) {
                    sqlite.rawQuery("SELECT COUNT(*) FROM " + table, null).use { cursor ->
                        assertTrue(cursor.moveToFirst())
                        assertEquals(1, cursor.getInt(0))
                    }
                }
            }
            val maps = File("/proc/self/maps").readText()
            assertFalse(maps.contains("libgojni.so"))
            assertFalse(maps.contains("liba64shim"))
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test fun deviceBootRetiresProcessesAndKeepsFileMetadata() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "boot-db-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        var database = RosettaDatabase.open(context)
        val sentry = SystemId(UUID.randomUUID().toString())
        val gofer = SystemId(UUID.randomUUID().toString())
        val executor = SandboxId(UUID.randomUUID().toString())
        try {
            assertFalse(database.enterDeviceBoot(10))
            database.transaction {
                database.containers().insert(
                    RosettaDatabase.ContainerRow("test", "{}", ContainerInfo.STATE_RUNNING),
                )
                database.systems().createSentry(
                    SystemLaunch.Sentry(sentry, "test", "{}"),
                    "system0",
                )
                database.systems().createGofer(SystemLaunch.Gofer(gofer, sentry), "system1")
                database.sandboxes().createExecutor(
                    SandboxLaunch.Executor(executor, sentry, 2),
                    "sandbox0",
                )
                database.sandboxes().createProbe(
                    SandboxLaunch.Probe(SandboxId(UUID.randomUUID().toString()), "probe"),
                    "sandbox1",
                )
            }
            assertFalse(database.enterDeviceBoot(10))
            assertEquals(2, database.systems().all().size)
            assertEquals(2, database.sandboxes().all().size)
            database.close()
            seedExternalTables(context)
            database = RosettaDatabase.open(context)
            assertTrue(database.enterDeviceBoot(11))
            assertTrue(database.systems().all().isEmpty())
            assertTrue(database.sandboxes().all().isEmpty())
            assertNull(database.systems().containerSentry("test"))
            assertEquals(ContainerInfo.STATE_STOPPED, database.containers().get("test")?.status)
            SQLiteDatabase.openDatabase(
                context.getDatabasePath("rosetta.db").path,
                null,
                SQLiteDatabase.OPEN_READONLY,
            ).use { sqlite ->
                for (table in listOf("native_cache_objects", "file_inodes", "file_xattrs")) {
                    sqlite.rawQuery("SELECT COUNT(*) FROM " + table, null).use { cursor ->
                        assertTrue(cursor.moveToFirst())
                        assertEquals(1, cursor.getInt(0))
                    }
                }
            }
            assertFalse(database.enterDeviceBoot(11))
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    private fun seedExternalTables(context: Context) {
        SQLiteDatabase.openDatabase(
            context.getDatabasePath("rosetta.db").path,
            null,
            SQLiteDatabase.OPEN_READWRITE,
        ).use { sqlite ->
            sqlite.execSQL(
                "INSERT INTO native_cache_objects VALUES ('test','group','key','object.cache',4,1)",
            )
            sqlite.execSQL("INSERT INTO file_inodes VALUES ('test',1,2,0,0,420,NULL,NULL,1,1)")
            sqlite.execSQL("INSERT INTO file_xattrs VALUES ('test',1,2,'user.test',X'01')")
            sqlite.rawQuery(
                "SELECT name FROM sqlite_master WHERE type='table' AND name='workers'",
                null,
            ).use {
                assertEquals(0, it.count)
            }
        }
    }

    private suspend fun assertSingleGoferAndExecutorOwner(
        database: RosettaDatabase,
        owner: SystemId,
        gofer: SystemId,
    ) {
        val duplicate = SystemId(UUID.randomUUID().toString())
        try {
            database.systems().createGofer(SystemLaunch.Gofer(duplicate, owner), "system2")
            fail("A sentry must not own two gofers")
        } catch (_: SQLiteConstraintException) { }
        assertNull(database.systems().get(duplicate))
        assertEquals(gofer, database.systems().sentryGofer(owner)?.id)
        val invalid = SandboxId(UUID.randomUUID().toString())
        try {
            database.sandboxes().createExecutor(
                SandboxLaunch.Executor(invalid, gofer, 2),
                "sandbox1",
            )
            fail("An executor must belong to a sentry, not an arbitrary System")
        } catch (_: SQLiteConstraintException) { }
        assertNull(database.sandboxes().get(invalid))
        assertEquals(1, database.sandboxes().all().size)
    }

    private suspend fun assertComponentReservation(
        database: RosettaDatabase,
        executor: SandboxId,
    ): SandboxLaunch.Probe {
        val probe = SandboxLaunch.Probe(SandboxId(UUID.randomUUID().toString()), "operation")
        try {
            database.sandboxes().createProbe(probe, "sandbox0")
            fail("An occupied component cannot be allocated to probe")
        } catch (_: SQLiteConstraintException) { }
        assertNull(database.sandboxes().probe(probe.id))
        assertEquals(1, database.sandboxes().dead(executor, "sandbox0"))
        database.sandboxes().createProbe(probe, "sandbox0")
        assertEquals(0, database.sandboxes().dead(executor, "sandbox0"))
        assertEquals("sandbox0", database.sandboxes().get(probe.id)?.component)
        return probe
    }
}

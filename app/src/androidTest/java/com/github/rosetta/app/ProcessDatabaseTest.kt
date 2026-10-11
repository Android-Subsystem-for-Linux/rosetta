package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.database.sqlite.SQLiteConstraintException
import android.database.sqlite.SQLiteDatabase
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.workers.ExecutorRole
import com.github.rosetta.workers.GoferRole
import com.github.rosetta.workers.RosettaDatabase
import com.github.rosetta.workers.SentryRole
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ProcessState
import com.github.rosetta.workers.parcel.RoleKey
import com.github.rosetta.workers.parcel.WorkerDescription
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch
import java.io.File
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class ProcessDatabaseTest {
    @Test
    fun birthSnapshotsAndUnifiedComponentOwnershipSurviveReopen() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "worker-db-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        var database = RosettaDatabase.open(context)
        val owner = WorkerId(UUID.randomUUID().toString())
        val gofer = WorkerId(UUID.randomUUID().toString())
        val executor = WorkerId(UUID.randomUUID().toString())
        val births = listOf(
            WorkerLaunch(
                owner,
                RoleKey("sentry"),
                SentryRole.Arguments("test", "{\"args\":[\"quote\\\"\",\"snowman\\u2603\"]}"),
            ),
            WorkerLaunch(gofer, RoleKey("gofer"), GoferRole.Arguments(owner)),
            WorkerLaunch(executor, RoleKey("executor"), ExecutorRole.Arguments(owner, 2)),
        )
        try {
            var store = database.workerStore()
            database.transaction {
                database.containers().insert(RosettaDatabase.ContainerRow("test", "{}"))
                births.forEach { store.reserve(it, listOf("worker0", "worker1", "worker2")) }
                database.sentries().insert(RosettaDatabase.SentryRow(owner, "test"))
                database.gofers().insert(RosettaDatabase.GoferRow(gofer, owner))
                database.executors().insert(RosettaDatabase.ExecutorRow(executor, owner))
            }
            assertEquals(births, store.all().map { it.launch })
            assertJsonEncoding(database, births)
            rejectSecondGofer(database, owner)
            assertEquals(3, store.all().size)

            val description = WorkerDescription(births[2], "birth", 1234, 10000)
            store.describe(description)
            store.ready(executor, "worker2")
            database.close()
            database = RosettaDatabase.open(context)
            store = database.workerStore()
            assertEquals(births, store.all().map { it.launch })
            assertEquals(ProcessState.READY, store.get(executor)?.state)
            assertEquals("birth", store.get(executor)?.instanceToken)
            assertEquals(owner, database.executors().get(executor)?.ownerSentryId)

            store.stopping(executor)
            assertTrue(store.dead(executor, "worker2"))
            store.retire(executor)
            val generic = WorkerLaunch(
                WorkerId(UUID.randomUUID().toString()),
                RoleKey("gofer"),
                GoferRole.Arguments(owner),
            )
            assertEquals("worker2", store.reserve(generic, listOf("worker2")))
            assertEquals(generic, store.get(generic.id)?.launch)
            assertNull(database.gofers().get(generic.id))
            assertNull(database.executors().get(generic.id))
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    private suspend fun assertJsonEncoding(database: RosettaDatabase, births: List<WorkerLaunch>) {
        val sentryJson =
            JSONObject(requireNotNull(database.workers().get(births[0].id)).argumentsJson)
        assertEquals(
            (births[0].arguments as SentryRole.Arguments).specJson,
            sentryJson.getString("specJson"),
        )
        val executorJson =
            JSONObject(requireNotNull(database.workers().get(births[2].id)).argumentsJson)
        assertEquals(2, executorJson.getInt("nativeThreads"))
        assertEquals(
            births[0].id.value,
            executorJson.getJSONObject("ownerSentryId").getString("value"),
        )
    }

    private suspend fun rejectSecondGofer(database: RosettaDatabase, owner: WorkerId) {
        try {
            database.transaction {
                val duplicate = WorkerLaunch(
                    WorkerId(UUID.randomUUID().toString()),
                    RoleKey("gofer"),
                    GoferRole.Arguments(owner),
                )
                database.workerStore().reserve(duplicate, listOf("worker3"))
                database.gofers().insert(RosettaDatabase.GoferRow(duplicate.id, owner))
            }
            fail("Second gofer unexpectedly accepted")
        } catch (_: SQLiteConstraintException) {
            // The public birth row must roll back with the conflicting gofer relationship.
        }
    }

    @Test
    fun deviceBootRetiresWorkersWithoutErasingBusinessData() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "worker-boot-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        val database = RosettaDatabase.open(context)
        val owner = WorkerId(UUID.randomUUID().toString())
        try {
            assertEquals(false, database.enterDeviceBoot(10))
            database.transaction {
                database.containers().insert(RosettaDatabase.ContainerRow("test", "{}"))
                database.workerStore().reserve(
                    WorkerLaunch(owner, RoleKey("sentry"), SentryRole.Arguments("test", "{}")),
                    listOf("worker0"),
                )
                database.sentries().insert(RosettaDatabase.SentryRow(owner, "test"))
            }
            seedFileMetadata(context)
            assertEquals(false, database.enterDeviceBoot(10))
            assertNotNull(database.workers().get(owner))
            assertEquals(true, database.enterDeviceBoot(11))
            assertTrue(database.workers().all().isEmpty())
            assertNull(database.sentries().get(owner))
            assertEquals(ContainerInfo.STATE_STOPPED, database.containers().get("test")?.status)
            assertEquals(-1, database.containers().get("test")?.exitCode)
            SQLiteDatabase.openDatabase(
                context.getDatabasePath("rosetta.db").path,
                null,
                SQLiteDatabase.OPEN_READONLY,
            ).use {
                it.rawQuery("SELECT COUNT(*) FROM file_inodes", null).use { cursor ->
                    assertTrue(cursor.moveToFirst())
                    assertEquals(1, cursor.getInt(0))
                }
                it.rawQuery(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name IN " +
                        "('systems','sandboxes','probes')",
                    null,
                ).use { cursor -> assertEquals(0, cursor.count) }
            }
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    private fun seedFileMetadata(context: Context) {
        SQLiteDatabase.openDatabase(
            context.getDatabasePath("rosetta.db").path,
            null,
            SQLiteDatabase.OPEN_READWRITE,
        ).use {
            it.execSQL(
                "INSERT INTO file_inodes " +
                    "(container_id,host_dev,host_ino,uid,gid,mode,metadata_ctime_ns,revision) " +
                    "VALUES ('test',1,2,0,0,420,0,1)",
            )
        }
    }

    private class DatabaseContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        override fun getApplicationContext(): Context = this
        override fun getDatabasePath(name: String): File = File(directory, name)
    }
}

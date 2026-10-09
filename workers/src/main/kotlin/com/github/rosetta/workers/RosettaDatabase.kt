package com.github.rosetta.workers

import android.content.Context
import androidx.room.ColumnInfo
import androidx.room.Dao
import androidx.room.Database
import androidx.room.Entity
import androidx.room.ForeignKey
import androidx.room.Index
import androidx.room.Insert
import androidx.room.PrimaryKey
import androidx.room.Query
import androidx.room.Room
import androidx.room.RoomDatabase
import androidx.room.Transactor.SQLiteTransactionType
import androidx.room.TypeConverter
import androidx.room.TypeConverters
import androidx.room.useWriterConnection
import androidx.sqlite.SQLiteConnection
import androidx.sqlite.driver.AndroidSQLiteDriver
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ProcessState
import com.github.rosetta.workers.parcel.RoleKey
import com.github.rosetta.workers.parcel.WorkerDescription
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch

@Database(
    entities = [
        RosettaDatabase.SupervisorState::class,
        RosettaDatabase.ContainerRow::class,
        RosettaDatabase.WorkerRow::class,
        RosettaDatabase.SentryRow::class,
        RosettaDatabase.GoferRow::class,
        RosettaDatabase.ExecutorRow::class,
    ],
    version = 1,
    exportSchema = false,
)
@TypeConverters(RosettaDatabase.Values::class)
abstract class RosettaDatabase : RoomDatabase() {
    @Entity(tableName = "supervisor_state")
    data class SupervisorState(
        @PrimaryKey val singleton: Int = 0,
        @ColumnInfo(name = "boot_count") val bootCount: Int,
    )

    @Entity(tableName = "containers")
    data class ContainerRow(
        @PrimaryKey val id: String,
        @ColumnInfo(name = "spec_json") val specJson: String,
        val status: Int = ContainerInfo.STATE_CREATING,
        @ColumnInfo(name = "exit_code") val exitCode: Int = 0,
        @ColumnInfo(name = "logical_capacity") val logicalCapacity: Long = 0,
    )

    @Entity(tableName = "workers", indices = [Index(value = ["component"], unique = true)])
    data class WorkerRow(
        @PrimaryKey @ColumnInfo(name = "worker_id") val id: WorkerId,
        @ColumnInfo(name = "role_key") val role: RoleKey,
        @ColumnInfo(name = "arguments_json") val argumentsJson: String,
        val component: String?,
        val state: ProcessState = ProcessState.STARTING,
        @ColumnInfo(name = "instance_token") val instanceToken: String? = null,
        val pid: Int? = null,
        val uid: Int? = null,
    )

    @Entity(
        tableName = "sentries",
        indices = [Index(value = ["container_id"], unique = true)],
        foreignKeys = [
            ForeignKey(
                entity = WorkerRow::class,
                parentColumns = ["worker_id"],
                childColumns = ["worker_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
            ForeignKey(
                entity = ContainerRow::class,
                parentColumns = ["id"],
                childColumns = ["container_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
        ],
    )
    data class SentryRow(
        @PrimaryKey @ColumnInfo(name = "worker_id") val id: WorkerId,
        @ColumnInfo(name = "container_id") val containerId: String,
    )

    @Entity(
        tableName = "gofers",
        indices = [Index(value = ["sentry_id"], unique = true)],
        foreignKeys = [
            ForeignKey(
                entity = WorkerRow::class,
                parentColumns = ["worker_id"],
                childColumns = ["worker_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
            ForeignKey(
                entity = SentryRow::class,
                parentColumns = ["worker_id"],
                childColumns = ["sentry_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
        ],
    )
    data class GoferRow(
        @PrimaryKey @ColumnInfo(name = "worker_id") val id: WorkerId,
        @ColumnInfo(name = "sentry_id") val ownerSentryId: WorkerId,
    )

    @Entity(
        tableName = "executors",
        indices = [Index("sentry_id")],
        foreignKeys = [
            ForeignKey(
                entity = WorkerRow::class,
                parentColumns = ["worker_id"],
                childColumns = ["worker_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
            ForeignKey(
                entity = SentryRow::class,
                parentColumns = ["worker_id"],
                childColumns = ["sentry_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
        ],
    )
    data class ExecutorRow(
        @PrimaryKey @ColumnInfo(name = "worker_id") val id: WorkerId,
        @ColumnInfo(name = "sentry_id") val ownerSentryId: WorkerId,
    )

    class Values {
        @TypeConverter fun workerId(value: String?): WorkerId? = value?.let(::WorkerId)

        @TypeConverter fun workerValue(value: WorkerId?): String? = value?.value

        @TypeConverter fun state(value: String): ProcessState = ProcessState.valueOf(value)

        @TypeConverter fun stateValue(value: ProcessState): String = value.name

        @TypeConverter fun role(value: String): RoleKey = RoleKey(value)

        @TypeConverter fun roleValue(value: RoleKey): String = value.value
    }

    @Dao
    interface Containers {
        @Query("SELECT * FROM containers WHERE id=:id")
        suspend fun get(id: String): ContainerRow?

        @Query("SELECT * FROM containers ORDER BY id")
        suspend fun all(): List<ContainerRow>

        @Insert suspend fun insert(row: ContainerRow)

        @Query(
            """
            UPDATE containers SET status=:next, exit_code=CASE WHEN :next=4 THEN :code
            ELSE exit_code END WHERE id=:id AND status IN (:expected) AND EXISTS (SELECT 1
            FROM sentries WHERE container_id=:id AND worker_id=:owner)
            """,
        )
        suspend fun state(
            id: String,
            owner: WorkerId,
            expected: List<Int>,
            next: Int,
            code: Int,
        ): Int

        @Query(
            """
            UPDATE containers SET status=:state, exit_code=CASE WHEN :state=4 THEN :code
            ELSE exit_code END WHERE id=:id AND EXISTS (SELECT 1 FROM sentries WHERE
            container_id=:id AND worker_id=:owner)
            """,
        )
        suspend fun recover(id: String, owner: WorkerId, state: Int, code: Int): Int

        @Query(
            """
            UPDATE containers SET logical_capacity=:capacity WHERE id=:id AND status<>4
            AND logical_capacity=0 AND EXISTS (SELECT 1 FROM sentries WHERE
            container_id=:id AND worker_id=:owner)
            """,
        )
        suspend fun initialCapacity(id: String, owner: WorkerId, capacity: Long): Int

        @Query("DELETE FROM containers WHERE id=:id")
        suspend fun delete(id: String): Int
    }

    @Dao
    interface WorkerDao {
        @Query("SELECT * FROM workers WHERE worker_id=:id")
        suspend fun get(id: WorkerId): WorkerRow?

        @Query("SELECT * FROM workers ORDER BY rowid")
        suspend fun all(): List<WorkerRow>

        @Insert suspend fun insert(row: WorkerRow)

        @Query(
            """
            UPDATE workers SET instance_token=:token,pid=:pid,uid=:uid WHERE worker_id=:id
            AND state IN ('STARTING','READY') AND (instance_token IS NULL OR
            (instance_token=:token AND pid=:pid AND uid=:uid))
            """,
        )
        suspend fun describe(id: WorkerId, token: String, pid: Int, uid: Int): Int

        @Query(
            """
            UPDATE workers SET state='READY' WHERE worker_id=:id AND component=:component
            AND instance_token IS NOT NULL AND state IN ('STARTING','READY')
            """,
        )
        suspend fun ready(id: WorkerId, component: String): Int

        @Query(
            """
            UPDATE workers SET state='STOPPING' WHERE worker_id=:id
            AND state IN ('STARTING','READY')
            """,
        )
        suspend fun stopping(id: WorkerId): Int

        @Query(
            """
            UPDATE workers SET state='DEAD',component=NULL WHERE worker_id=:id
            AND component=:component AND state<>'DEAD'
            """,
        )
        suspend fun dead(id: WorkerId, component: String): Int

        @Query("DELETE FROM workers WHERE worker_id=:id AND state='DEAD'")
        suspend fun deleteDead(id: WorkerId): Int

        @Query("DELETE FROM workers")
        suspend fun clear()
    }

    @Dao
    interface SentryDao {
        @Query("SELECT * FROM sentries WHERE worker_id=:id")
        suspend fun get(id: WorkerId): SentryRow?

        @Query("SELECT * FROM sentries WHERE container_id=:id")
        suspend fun forContainer(id: String): SentryRow?

        @Insert suspend fun insert(row: SentryRow)

        @Query("DELETE FROM sentries WHERE worker_id=:id")
        suspend fun delete(id: WorkerId)

        @Query("DELETE FROM sentries")
        suspend fun clear()
    }

    @Dao
    interface GoferDao {
        @Query("SELECT * FROM gofers WHERE worker_id=:id")
        suspend fun get(id: WorkerId): GoferRow?

        @Query("SELECT * FROM gofers WHERE sentry_id=:owner")
        suspend fun forSentry(owner: WorkerId): GoferRow?

        @Insert suspend fun insert(row: GoferRow)

        @Query("DELETE FROM gofers WHERE worker_id=:id")
        suspend fun delete(id: WorkerId)

        @Query("DELETE FROM gofers")
        suspend fun clear()
    }

    @Dao
    interface ExecutorDao {
        @Query("SELECT * FROM executors WHERE worker_id=:id")
        suspend fun get(id: WorkerId): ExecutorRow?

        @Query("SELECT * FROM executors WHERE sentry_id=:owner")
        suspend fun forSentry(owner: WorkerId): List<ExecutorRow>

        @Insert suspend fun insert(row: ExecutorRow)

        @Query("DELETE FROM executors WHERE worker_id=:id")
        suspend fun delete(id: WorkerId)

        @Query("DELETE FROM executors")
        suspend fun clear()
    }

    @Dao
    interface SupervisorStateDao {
        @Query("SELECT * FROM supervisor_state WHERE singleton=0")
        suspend fun get(): SupervisorState?

        @Insert(onConflict = androidx.room.OnConflictStrategy.REPLACE)
        suspend fun save(state: SupervisorState)

        @Query("UPDATE containers SET status=:stopped, exit_code=:code WHERE status<>:stopped")
        suspend fun stopContainers(stopped: Int, code: Int)
    }

    abstract fun containers(): Containers
    abstract fun workers(): WorkerDao
    abstract fun sentries(): SentryDao
    abstract fun gofers(): GoferDao
    abstract fun executors(): ExecutorDao
    abstract fun supervisorState(): SupervisorStateDao

    fun workerStore(): WorkerStore = Store(this)

    /** Business relationships are not a requirement for a generic Role. */
    suspend fun retireWorker(id: WorkerId) = transaction {
        val row = workers().get(id) ?: return@transaction
        check(row.state == ProcessState.DEAD)
        gofers().delete(id)
        executors().delete(id)
        sentries().delete(id)
        check(workers().deleteDead(id) == 1)
    }

    private class Store(private val database: RosettaDatabase) : WorkerStore {
        private val dao = database.workers()

        override suspend fun reserve(launch: WorkerLaunch, components: List<String>): String {
            val snapshot = RoleFactoryRegistry.get(launch.role).encodeArguments(launch.arguments)
            return database.transaction {
                val occupied = dao.all().mapNotNull { it.component }.toSet()
                val component = components.firstOrNull { it !in occupied }
                    ?: throw WorkerStore.ComponentsExhausted()
                dao.insert(WorkerRow(launch.id, launch.role, snapshot, component))
                component
            }
        }

        override suspend fun get(id: WorkerId): WorkerStore.Record? = dao.get(id)?.let(::record)
        override suspend fun all(): List<WorkerStore.Record> = dao.all().map(::record)

        override suspend fun describe(value: WorkerDescription) {
            check(
                dao.describe(
                    value.launch.id,
                    value.instanceToken,
                    value.pid,
                    value.uid,
                ) == 1,
            ) { "Worker birth changed" }
        }
        override suspend fun ready(id: WorkerId, component: String) {
            check(dao.ready(id, component) == 1) { "Worker reservation changed" }
        }
        override suspend fun stopping(id: WorkerId) {
            dao.stopping(id)
        }
        override suspend fun dead(id: WorkerId, component: String): Boolean =
            dao.dead(id, component) == 1
        override suspend fun retire(id: WorkerId) = database.retireWorker(id)

        private fun record(row: WorkerRow) = WorkerStore.Record(
            WorkerLaunch(
                row.id,
                row.role,
                RoleFactoryRegistry.get(row.role).decodeArguments(row.argumentsJson),
            ),
            row.component,
            row.state,
            row.instanceToken,
            row.pid,
            row.uid,
        )
    }

    suspend fun enterDeviceBoot(bootCount: Int): Boolean = transaction {
        require(bootCount >= 0)
        val state = supervisorState()
        val previous = state.get()
        val changed = previous != null && previous.bootCount != bootCount
        if (changed) {
            state.stopContainers(ContainerInfo.STATE_STOPPED, -1)
            executors().clear()
            gofers().clear()
            sentries().clear()
            workers().clear()
        }
        if (previous == null || changed) state.save(SupervisorState(bootCount = bootCount))
        changed
    }

    suspend fun <T> transaction(action: suspend () -> T): T = useWriterConnection { connection ->
        connection.withTransaction(SQLiteTransactionType.IMMEDIATE) { action() }
    }

    suspend fun removeNativePartitions(containerId: String) = useWriterConnection { connection ->
        connection.withTransaction(SQLiteTransactionType.IMMEDIATE) {
            for (table in listOf("file_xattrs", "file_inodes", "native_cache_objects")) {
                usePrepared("DELETE FROM $table WHERE container_id=?") {
                    it.bindText(1, containerId)
                    it.step()
                }
            }
        }
    }

    companion object {
        fun open(context: Context): RosettaDatabase = Room.databaseBuilder(
            context.applicationContext,
            RosettaDatabase::class.java,
            "rosetta.db",
        )
            .setDriver(AndroidSQLiteDriver())
            .setJournalMode(JournalMode.WRITE_AHEAD_LOGGING)
            .addCallback(object : Callback() {
                override fun onCreate(connection: SQLiteConnection) {
                    execute(
                        connection,
                        """
                        CREATE TABLE native_cache_objects (container_id TEXT NOT NULL, group_key TEXT
                        NOT NULL, object_key TEXT NOT NULL, relative_path TEXT NOT NULL, byte_size
                        INTEGER NOT NULL CHECK(byte_size >= 0), last_access_ms INTEGER NOT NULL,
                        PRIMARY KEY(container_id,group_key,object_key))
                        """,
                    )
                    execute(
                        connection,
                        """
                        CREATE INDEX native_cache_objects_lru ON
                        native_cache_objects(container_id,last_access_ms)
                        """,
                    )
                    execute(
                        connection,
                        """
                        CREATE INDEX native_cache_objects_global_lru ON
                        native_cache_objects(last_access_ms)
                        """,
                    )
                    execute(
                        connection,
                        """
                        CREATE TABLE file_inodes (container_id TEXT NOT NULL, host_dev INTEGER
                        NOT NULL, host_ino INTEGER NOT NULL, uid INTEGER NOT NULL, gid INTEGER
                        NOT NULL, mode INTEGER NOT NULL, access_acl BLOB, default_acl BLOB,
                        metadata_ctime_ns INTEGER NOT NULL, revision INTEGER NOT NULL,
                        PRIMARY KEY(container_id,host_dev,host_ino))
                        """,
                    )
                    execute(
                        connection,
                        """
                        CREATE TABLE file_xattrs (container_id TEXT NOT NULL, host_dev INTEGER
                        NOT NULL, host_ino INTEGER NOT NULL, name TEXT NOT NULL, value BLOB
                        NOT NULL, PRIMARY KEY(container_id,host_dev,host_ino,name),
                        FOREIGN KEY(container_id,host_dev,host_ino) REFERENCES
                        file_inodes(container_id,host_dev,host_ino) ON DELETE CASCADE)
                        """,
                    )
                }
                override fun onOpen(connection: SQLiteConnection) {
                    execute(connection, "PRAGMA synchronous=NORMAL")
                    execute(connection, "PRAGMA busy_timeout=5000")
                }
            }).build()

        private fun execute(connection: SQLiteConnection, sql: String) {
            connection.prepare(sql).use { it.step() }
        }
    }
}

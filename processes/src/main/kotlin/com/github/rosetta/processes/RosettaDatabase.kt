package com.github.rosetta.processes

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
import androidx.room.Transaction
import androidx.room.Transactor.SQLiteTransactionType
import androidx.room.TypeConverter
import androidx.room.TypeConverters
import androidx.room.useWriterConnection
import androidx.sqlite.SQLiteConnection
import androidx.sqlite.driver.AndroidSQLiteDriver
import com.github.rosetta.processes.parcel.ContainerInfo
import com.github.rosetta.processes.parcel.ProcessState
import com.github.rosetta.processes.parcel.SandboxId
import com.github.rosetta.processes.parcel.SandboxLaunch
import com.github.rosetta.processes.parcel.SandboxRole
import com.github.rosetta.processes.parcel.SystemId
import com.github.rosetta.processes.parcel.SystemLaunch
import com.github.rosetta.processes.parcel.SystemRole

@Database(
    entities = [
        RosettaDatabase.SupervisorState::class,
        RosettaDatabase.ContainerRow::class, RosettaDatabase.SystemRow::class,
        RosettaDatabase.SandboxRow::class, RosettaDatabase.SentryRow::class,
        RosettaDatabase.GoferRow::class,
        RosettaDatabase.ExecutorRow::class, RosettaDatabase.ProbeRow::class,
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

    @Dao
    abstract class SupervisorStateDao {
        @Query("SELECT * FROM supervisor_state WHERE singleton=0")
        abstract suspend fun get(): SupervisorState?

        @Insert(onConflict = androidx.room.OnConflictStrategy.REPLACE)
        abstract suspend fun save(state: SupervisorState)

        @Query("UPDATE containers SET status=:stopped, exit_code=:code WHERE status<>:stopped")
        abstract suspend fun stopContainers(stopped: Int, code: Int)

        @Query("DELETE FROM probes")
        abstract suspend fun clearProbes()

        @Query("DELETE FROM executors")
        abstract suspend fun clearExecutors()

        @Query("DELETE FROM sandboxes")
        abstract suspend fun clearSandboxes()

        @Query("DELETE FROM gofers")
        abstract suspend fun clearGofers()

        @Query("DELETE FROM sentries")
        abstract suspend fun clearSentries()

        @Query("DELETE FROM systems")
        abstract suspend fun clearSystems()
    }

    @Entity(tableName = "containers")
    data class ContainerRow(
        @PrimaryKey val id: String,
        @ColumnInfo(name = "spec_json") val specJson: String,
        val status: Int = ContainerInfo.STATE_CREATING,
        @ColumnInfo(name = "exit_code") val exitCode: Int = 0,
        @ColumnInfo(name = "logical_capacity") val logicalCapacity: Long = 0,
    )

    @Entity(tableName = "systems", indices = [Index(value = ["component"], unique = true)])
    data class SystemRow(
        @PrimaryKey @ColumnInfo(name = "system_id") val id: SystemId,
        val role: SystemRole,
        val component: String?,
        val state: ProcessState = ProcessState.STARTING,
        @ColumnInfo(name = "process_token") val processToken: String? = null,
        val pid: Int? = null,
        val uid: Int? = null,
    )

    @Entity(tableName = "sandboxes", indices = [Index(value = ["component"], unique = true)])
    data class SandboxRow(
        @PrimaryKey @ColumnInfo(name = "sandbox_id") val id: SandboxId,
        val role: SandboxRole,
        val component: String?,
        val state: ProcessState = ProcessState.STARTING,
    )

    @Entity(
        tableName = "sentries",
        indices = [Index(value = ["container_id"], unique = true)],
        foreignKeys = [
            ForeignKey(
                entity = SystemRow::class,
                parentColumns = ["system_id"],
                childColumns = ["system_id"],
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
        @PrimaryKey @ColumnInfo(name = "system_id") val id: SystemId,
        @ColumnInfo(name = "container_id") val containerId: String,
    )

    @Entity(
        tableName = "gofers",
        indices = [Index(value = ["sentry_id"], unique = true)],
        foreignKeys = [
            ForeignKey(
                entity = SystemRow::class,
                parentColumns = ["system_id"],
                childColumns = ["system_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
            ForeignKey(
                entity = SentryRow::class,
                parentColumns = ["system_id"],
                childColumns = ["sentry_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
        ],
    )
    data class GoferRow(
        @PrimaryKey @ColumnInfo(name = "system_id") val id: SystemId,
        @ColumnInfo(name = "sentry_id") val ownerSentryId: SystemId,
    )

    @Entity(
        tableName = "executors",
        indices = [Index("sentry_id")],
        foreignKeys = [
            ForeignKey(
                entity = SandboxRow::class,
                parentColumns = ["sandbox_id"],
                childColumns = ["sandbox_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
            ForeignKey(
                entity = SentryRow::class,
                parentColumns = ["system_id"],
                childColumns = ["sentry_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
        ],
    )
    data class ExecutorRow(
        @PrimaryKey @ColumnInfo(name = "sandbox_id") val id: SandboxId,
        @ColumnInfo(name = "sentry_id") val ownerSentryId: SystemId,
        @ColumnInfo(name = "native_threads") val nativeThreads: Int,
    )

    @Entity(
        tableName = "probes",
        indices = [Index(value = ["operation_id"], unique = true)],
        foreignKeys = [
            ForeignKey(
                entity = SandboxRow::class,
                parentColumns = ["sandbox_id"],
                childColumns = ["sandbox_id"],
                onDelete = ForeignKey.RESTRICT,
            ),
        ],
    )
    data class ProbeRow(
        @PrimaryKey @ColumnInfo(name = "sandbox_id") val id: SandboxId,
        @ColumnInfo(name = "operation_id") val operationId: String,
    )

    class Values {
        @TypeConverter fun systemId(value: String?): SystemId? = value?.let(::SystemId)

        @TypeConverter fun systemValue(value: SystemId?): String? = value?.value

        @TypeConverter fun sandboxId(value: String?): SandboxId? = value?.let(::SandboxId)

        @TypeConverter fun sandboxValue(value: SandboxId?): String? = value?.value

        @TypeConverter fun state(value: String): ProcessState = ProcessState.valueOf(value)

        @TypeConverter fun stateValue(value: ProcessState): String = value.name

        @TypeConverter fun systemRole(value: String): SystemRole = SystemRole.valueOf(value)

        @TypeConverter fun systemRoleValue(value: SystemRole): String = value.name

        @TypeConverter fun sandboxRole(value: String): SandboxRole = SandboxRole.valueOf(value)

        @TypeConverter fun sandboxRoleValue(value: SandboxRole): String = value.name
    }

    @Dao
    abstract class Containers {
        @Query("SELECT * FROM containers WHERE id=:id")
        abstract suspend fun get(id: String): ContainerRow?

        @Query("SELECT * FROM containers ORDER BY id")
        abstract suspend fun all(): List<ContainerRow>

        @Insert abstract suspend fun insert(row: ContainerRow)

        @Query(
            """
            UPDATE containers SET status=:next, exit_code=CASE WHEN :next=4 THEN :code
            ELSE exit_code END WHERE id=:id AND status IN (:expected) AND EXISTS (SELECT 1
            FROM sentries WHERE container_id=:id AND system_id=:owner)
            """,
        )
        abstract suspend fun state(
            id: String,
            owner: SystemId,
            expected: List<Int>,
            next: Int,
            code: Int,
        ): Int

        @Query(
            """
            UPDATE containers SET status=:state, exit_code=CASE WHEN :state=4 THEN :code
            ELSE exit_code END WHERE id=:id AND EXISTS (SELECT 1 FROM sentries WHERE
            container_id=:id AND system_id=:owner)
            """,
        )
        abstract suspend fun recover(id: String, owner: SystemId, state: Int, code: Int): Int

        @Query(
            """
            UPDATE containers SET logical_capacity=:capacity WHERE id=:id AND status<>4
            AND logical_capacity=0 AND EXISTS (SELECT 1 FROM sentries WHERE
            container_id=:id AND system_id=:owner)
            """,
        )
        abstract suspend fun initialCapacity(id: String, owner: SystemId, capacity: Long): Int

        @Query("DELETE FROM containers WHERE id=:id")
        abstract suspend fun delete(id: String): Int
    }

    @Dao
    abstract class SystemDao {
        @Query("SELECT * FROM systems WHERE system_id=:id")
        abstract suspend fun get(id: SystemId): SystemRow?

        @Query("SELECT * FROM systems ORDER BY rowid")
        abstract suspend fun all(): List<SystemRow>

        @Query("SELECT * FROM sentries WHERE system_id=:id")
        abstract suspend fun sentry(id: SystemId): SentryRow?

        @Query("SELECT * FROM sentries WHERE container_id=:id")
        abstract suspend fun containerSentry(id: String): SentryRow?

        @Query("SELECT * FROM gofers WHERE system_id=:id")
        abstract suspend fun gofer(id: SystemId): GoferRow?

        @Query("SELECT * FROM gofers WHERE sentry_id=:owner")
        abstract suspend fun sentryGofer(owner: SystemId): GoferRow?

        @Insert protected abstract suspend fun insert(row: SystemRow)

        @Insert protected abstract suspend fun insertSentry(row: SentryRow)

        @Insert protected abstract suspend fun insertGofer(row: GoferRow)

        @Transaction open suspend fun createSentry(launch: SystemLaunch.Sentry, component: String) {
            insert(SystemRow(launch.id, SystemRole.SENTRY, component))
            insertSentry(SentryRow(launch.id, launch.containerId))
        }

        @Transaction open suspend fun createGofer(launch: SystemLaunch.Gofer, component: String) {
            insert(SystemRow(launch.id, SystemRole.GOFER, component))
            insertGofer(GoferRow(launch.id, launch.ownerSentryId))
        }

        @Query(
            """
            UPDATE systems SET process_token=:token,pid=:pid,uid=:uid WHERE system_id=:id
            AND state IN ('STARTING','READY') AND (process_token IS NULL OR
            (process_token=:token AND pid=:pid AND uid=:uid))
            """,
        )
        abstract suspend fun describe(id: SystemId, token: String, pid: Int, uid: Int): Int

        @Query(
            """
            UPDATE systems SET state='READY' WHERE system_id=:id AND component=:component
            AND state IN ('STARTING','READY')
            """,
        )
        abstract suspend fun ready(id: SystemId, component: String): Int

        @Query(
            """
            UPDATE systems SET state='STOPPING' WHERE system_id=:id AND state IN
            ('STARTING','READY')
            """,
        )
        abstract suspend fun stopping(id: SystemId): Int

        @Query(
            """
            UPDATE systems SET state='DEAD',component=NULL WHERE system_id=:id AND
            component=:component AND state<>'DEAD'
            """,
        )
        abstract suspend fun dead(id: SystemId, component: String): Int

        @Query("DELETE FROM gofers WHERE system_id=:id")
        protected abstract suspend fun deleteGofer(id: SystemId)

        @Query("DELETE FROM sentries WHERE system_id=:id")
        abstract suspend fun deleteSentry(id: SystemId)

        @Query("DELETE FROM systems WHERE system_id=:id AND state='DEAD'")
        abstract suspend fun deleteDead(id: SystemId): Int

        @Transaction open suspend fun retireGofer(id: SystemId) {
            check(get(id)?.state == ProcessState.DEAD)
            deleteGofer(id)
            check(deleteDead(id) == 1)
        }
    }

    @Dao
    abstract class SandboxDao {
        @Query("SELECT * FROM sandboxes WHERE sandbox_id=:id")
        abstract suspend fun get(id: SandboxId): SandboxRow?

        @Query("SELECT * FROM sandboxes ORDER BY rowid")
        abstract suspend fun all(): List<SandboxRow>

        @Query("SELECT * FROM executors WHERE sandbox_id=:id")
        abstract suspend fun executor(id: SandboxId): ExecutorRow?

        @Query("SELECT * FROM executors WHERE sentry_id=:owner")
        abstract suspend fun executors(owner: SystemId): List<ExecutorRow>

        @Query("SELECT * FROM probes WHERE sandbox_id=:id")
        abstract suspend fun probe(id: SandboxId): ProbeRow?

        @Insert protected abstract suspend fun insert(row: SandboxRow)

        @Insert protected abstract suspend fun insertExecutor(row: ExecutorRow)

        @Insert protected abstract suspend fun insertProbe(row: ProbeRow)

        @Transaction
        open suspend fun createExecutor(launch: SandboxLaunch.Executor, component: String) {
            insert(SandboxRow(launch.id, SandboxRole.EXECUTOR, component))
            insertExecutor(ExecutorRow(launch.id, launch.ownerSentryId, launch.nativeThreads))
        }

        @Transaction open suspend fun createProbe(launch: SandboxLaunch.Probe, component: String) {
            insert(SandboxRow(launch.id, SandboxRole.PROBE, component))
            insertProbe(ProbeRow(launch.id, launch.operationId))
        }

        @Query(
            """
            UPDATE sandboxes SET state='READY' WHERE sandbox_id=:id AND
            component=:component AND state IN ('STARTING','READY')
            """,
        )
        abstract suspend fun ready(id: SandboxId, component: String): Int

        @Query(
            """
            UPDATE sandboxes SET state='STOPPING' WHERE sandbox_id=:id AND state IN
            ('STARTING','READY')
            """,
        )
        abstract suspend fun stopping(id: SandboxId): Int

        @Query(
            """
            UPDATE sandboxes SET state='DEAD',component=NULL WHERE sandbox_id=:id AND
            component=:component AND state<>'DEAD'
            """,
        )
        abstract suspend fun dead(id: SandboxId, component: String): Int

        @Query("DELETE FROM executors WHERE sandbox_id=:id")
        protected abstract suspend fun deleteExecutor(id: SandboxId)

        @Query("DELETE FROM probes WHERE sandbox_id=:id")
        protected abstract suspend fun deleteProbe(id: SandboxId)

        @Query("DELETE FROM sandboxes WHERE sandbox_id=:id AND state='DEAD'")
        protected abstract suspend fun deleteDead(id: SandboxId): Int

        @Transaction open suspend fun retire(id: SandboxId) {
            check(get(id)?.state == ProcessState.DEAD)
            deleteExecutor(id)
            deleteProbe(id)
            check(deleteDead(id) == 1)
        }
    }

    abstract fun containers(): Containers
    abstract fun systems(): SystemDao
    abstract fun sandboxes(): SandboxDao
    abstract fun supervisorState(): SupervisorStateDao

    /** A changed device boot is authoritative proof that old processes ended. */
    suspend fun enterDeviceBoot(bootCount: Int): Boolean = transaction {
        require(bootCount >= 0)
        val state = supervisorState()
        val previous = state.get()
        val changed = previous != null && previous.bootCount != bootCount
        if (changed) {
            state.stopContainers(ContainerInfo.STATE_STOPPED, -1)
            state.clearProbes()
            state.clearExecutors()
            state.clearSandboxes()
            state.clearGofers()
            state.clearSentries()
            state.clearSystems()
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

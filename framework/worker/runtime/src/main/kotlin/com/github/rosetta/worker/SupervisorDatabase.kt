package com.github.rosetta.worker

import android.content.Context
import androidx.room.ColumnInfo
import androidx.room.Dao
import androidx.room.Database
import androidx.room.Entity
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
import com.github.rosetta.worker.parcel.ProcessState
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.WorkerId

@Database(
    entities = [SupervisorDatabase.SupervisorState::class, SupervisorDatabase.WorkerRow::class],
    version = 3,
    exportSchema = false,
)
@TypeConverters(SupervisorDatabase.Values::class)
abstract class SupervisorDatabase : RoomDatabase() {
    @Entity(tableName = "supervisor_state")
    data class SupervisorState(
        @PrimaryKey val singleton: Int = 0,
        @ColumnInfo(name = "boot_count") val bootCount: Int,
    )

    /**
     * One Worker birth. parent is the Worker that created it; name is globally unique across all
     * Workers. A named top-level Worker whose process died stays DEAD with exit_code until it is
     * stopped, like a process that its parent has not reaped; a named child Worker retires on death.
     */
    @Entity(
        tableName = "workers",
        indices = [
            Index(value = ["component"], unique = true),
            Index("parent"),
            Index(value = ["name"], unique = true),
        ],
    )
    data class WorkerRow(
        @PrimaryKey @ColumnInfo(name = "worker_id") val id: WorkerId,
        @ColumnInfo(name = "role_key") val role: RoleKey,
        @ColumnInfo(name = "arguments_json") val argumentsJson: String,
        val component: String?,
        val parent: WorkerId? = null,
        val name: String? = null,
        val state: ProcessState = ProcessState.STARTING,
        @ColumnInfo(name = "instance_token") val instanceToken: String? = null,
        val pid: Int? = null,
        val uid: Int? = null,
        @ColumnInfo(name = "exit_code") val exitCode: Int? = null,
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
    interface WorkerDao {
        @Query("SELECT * FROM workers WHERE worker_id=:id")
        suspend fun get(id: WorkerId): WorkerRow?

        @Query("SELECT * FROM workers ORDER BY rowid")
        suspend fun all(): List<WorkerRow>

        @Query("SELECT worker_id FROM workers WHERE state='READY' ORDER BY rowid")
        suspend fun readyIds(): List<WorkerId>

        @Query("SELECT * FROM workers WHERE parent=:parent ORDER BY rowid")
        suspend fun children(parent: WorkerId): List<WorkerRow>

        @Query("SELECT * FROM workers WHERE name=:name")
        suspend fun named(name: String): WorkerRow?

        @Query("SELECT component FROM workers WHERE component IS NOT NULL")
        suspend fun occupiedComponents(): List<String>

        @Query("SELECT COUNT(*) FROM workers WHERE component IS NOT NULL")
        suspend fun occupiedCount(): Int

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

        @Query("UPDATE workers SET exit_code=:code WHERE worker_id=:id")
        suspend fun reportExit(id: WorkerId, code: Int): Int

        @Query(
            """
            UPDATE workers SET exit_code=:code WHERE worker_id=:id AND state='DEAD'
            AND exit_code IS NULL
            """,
        )
        suspend fun killed(id: WorkerId, code: Int): Int

        @Query("DELETE FROM workers WHERE worker_id=:id AND state='DEAD'")
        suspend fun deleteDead(id: WorkerId): Int

        @Query("DELETE FROM workers")
        suspend fun clear()
    }

    @Dao
    interface SupervisorStateDao {
        @Query("SELECT * FROM supervisor_state WHERE singleton=0")
        suspend fun get(): SupervisorState?

        @Insert(onConflict = androidx.room.OnConflictStrategy.REPLACE)
        suspend fun save(state: SupervisorState)
    }

    abstract fun workers(): WorkerDao

    abstract fun supervisorState(): SupervisorStateDao

    fun workerStore(roles: RoleFactoryRegistry): WorkerStore = WorkerStore(this, roles)

    /** After a device reboot no Worker of the previous boot is alive. */
    suspend fun enterDeviceBoot(bootCount: Int): Boolean = transaction {
        require(bootCount >= 0)
        val state = supervisorState()
        val previous = state.get()
        val changed = previous != null && previous.bootCount != bootCount
        if (changed) workers().clear()
        if (previous == null || changed) state.save(SupervisorState(bootCount = bootCount))
        changed
    }

    suspend fun <T> transaction(action: suspend () -> T): T = useWriterConnection { connection ->
        connection.withTransaction(SQLiteTransactionType.IMMEDIATE) { action() }
    }

    companion object {
        // Deployment starts from empty data; a schema change drops the old tables.
        fun open(context: Context): SupervisorDatabase = Room.databaseBuilder(
            context.applicationContext,
            SupervisorDatabase::class.java,
            "supervisor.db",
        )
            .setDriver(AndroidSQLiteDriver())
            .setJournalMode(JournalMode.WRITE_AHEAD_LOGGING)
            .fallbackToDestructiveMigration(dropAllTables = true)
            .addCallback(object : Callback() {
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

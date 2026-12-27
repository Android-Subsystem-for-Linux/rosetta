package com.github.asl.process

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
import androidx.sqlite.driver.bundled.BundledSQLiteDriver
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.ProcessState

@Database(
    entities = [SupervisorDatabase.SupervisorState::class, SupervisorDatabase.EmployeeRow::class],
    version = 1,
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
     * One Employee birth. parent is the Employee that created it; name is globally unique across
     * all Employees. A named top-level Employee whose process died stays DEAD with exit_code until
     * it is stopped, like a process that its parent has not reaped; a named child Employee retires
     * on death.
     */
    @Entity(
        tableName = "employees",
        indices = [
            Index(value = ["component"], unique = true),
            Index("parent"),
            Index(value = ["name"], unique = true),
        ],
    )
    data class EmployeeRow(
        @PrimaryKey @ColumnInfo(name = "employee_id") val id: EmployeeId,
        @ColumnInfo(name = "employee_type") val type: EmployeeType,
        @ColumnInfo(name = "arguments_json") val argumentsJson: String,
        val component: String?,
        val parent: EmployeeId? = null,
        val name: String? = null,
        val state: ProcessState = ProcessState.STARTING,
        @ColumnInfo(name = "instance_token") val instanceToken: String? = null,
        val pid: Int? = null,
        val uid: Int? = null,
        @ColumnInfo(name = "exit_code") val exitCode: Int? = null,
    )

    class Values {
        @TypeConverter fun employeeId(value: String?): EmployeeId? = value?.let(::EmployeeId)

        @TypeConverter fun employeeValue(value: EmployeeId?): String? = value?.value

        @TypeConverter fun state(value: String): ProcessState = ProcessState.valueOf(value)

        @TypeConverter fun stateValue(value: ProcessState): String = value.name

        @TypeConverter fun employeeType(value: String): EmployeeType = EmployeeType(value)

        @TypeConverter fun employeeTypeValue(value: EmployeeType): String = value.value
    }

    @Dao
    interface EmployeeDao {
        @Query("SELECT * FROM employees WHERE employee_id=:id")
        suspend fun get(id: EmployeeId): EmployeeRow?

        @Query("SELECT * FROM employees ORDER BY rowid")
        suspend fun all(): List<EmployeeRow>

        @Query("SELECT employee_id FROM employees WHERE state='READY' ORDER BY rowid")
        suspend fun readyIds(): List<EmployeeId>

        @Query("SELECT * FROM employees WHERE parent=:parent ORDER BY rowid")
        suspend fun children(parent: EmployeeId): List<EmployeeRow>

        @Query("SELECT * FROM employees WHERE name=:name")
        suspend fun named(name: String): EmployeeRow?

        @Query("SELECT component FROM employees WHERE component IS NOT NULL")
        suspend fun occupiedComponents(): List<String>

        @Insert suspend fun insert(row: EmployeeRow)

        @Query(
            """
            UPDATE employees SET instance_token=:token,pid=:pid,uid=:uid WHERE employee_id=:id
            AND state IN ('STARTING','READY') AND (instance_token IS NULL OR
            (instance_token=:token AND pid=:pid AND uid=:uid))
            """,
        )
        suspend fun describe(id: EmployeeId, token: String, pid: Int, uid: Int): Int

        @Query(
            """
            UPDATE employees SET state='READY' WHERE employee_id=:id AND component=:component
            AND instance_token IS NOT NULL AND state IN ('STARTING','READY')
            """,
        )
        suspend fun ready(id: EmployeeId, component: String): Int

        @Query(
            """
            UPDATE employees SET state='STOPPING' WHERE employee_id=:id
            AND state IN ('STARTING','READY')
            """,
        )
        suspend fun stopping(id: EmployeeId): Int

        @Query(
            """
            UPDATE employees SET state='DEAD',component=NULL WHERE employee_id=:id
            AND component=:component AND state<>'DEAD'
            """,
        )
        suspend fun dead(id: EmployeeId, component: String): Int

        @Query("UPDATE employees SET exit_code=:code WHERE employee_id=:id")
        suspend fun reportExit(id: EmployeeId, code: Int): Int

        @Query(
            """
            UPDATE employees SET exit_code=:code WHERE employee_id=:id AND state='DEAD'
            AND exit_code IS NULL
            """,
        )
        suspend fun killed(id: EmployeeId, code: Int): Int

        @Query("DELETE FROM employees WHERE employee_id=:id AND state='DEAD'")
        suspend fun deleteDead(id: EmployeeId): Int

        @Query("DELETE FROM employees WHERE employee_id=:id")
        suspend fun delete(id: EmployeeId): Int

        @Query("DELETE FROM employees")
        suspend fun clear()
    }

    @Dao
    interface SupervisorStateDao {
        @Query("SELECT * FROM supervisor_state WHERE singleton=0")
        suspend fun get(): SupervisorState?

        @Insert(onConflict = androidx.room.OnConflictStrategy.REPLACE)
        suspend fun save(state: SupervisorState)
    }

    abstract fun employees(): EmployeeDao

    abstract fun supervisorState(): SupervisorStateDao

    fun employeeStore(factories: EmployeeFactoryRegistry): EmployeeStore =
        EmployeeStore(this, factories)

    /** After a device reboot no Employee of the previous boot is alive. */
    suspend fun enterDeviceBoot(bootCount: Int): Boolean = transaction {
        require(bootCount >= 0)
        val state = supervisorState()
        val previous = state.get()
        val changed = previous != null && previous.bootCount != bootCount
        if (changed) employees().clear()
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
            .setDriver(BundledSQLiteDriver())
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

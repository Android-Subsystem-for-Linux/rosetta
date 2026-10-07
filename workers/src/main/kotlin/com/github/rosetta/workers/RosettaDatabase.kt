package com.github.rosetta.workers

import android.content.Context
import androidx.room.ColumnInfo
import androidx.room.Dao
import androidx.room.Database
import androidx.room.Entity
import androidx.room.Insert
import androidx.room.PrimaryKey
import androidx.room.Query
import androidx.room.Room
import androidx.room.RoomDatabase
import androidx.room.Transactor.SQLiteTransactionType
import androidx.room.useWriterConnection
import androidx.sqlite.SQLiteConnection
import androidx.sqlite.driver.AndroidSQLiteDriver

@Database(entities = [RosettaDatabase.WorkerRow::class, RosettaDatabase.ContainerRow::class],
    version = 1, exportSchema = false)
abstract class RosettaDatabase : RoomDatabase() {
    @Entity(tableName = "workers")
    data class WorkerRow(
        @PrimaryKey @ColumnInfo(name = "worker_id") val workerId: String,
        @ColumnInfo(name = "host_binding", defaultValue = "''") val hostBinding: String = "",
        val role: String,
        @ColumnInfo(name = "container_id", defaultValue = "''") val containerId: String = "",
        @ColumnInfo(name = "parent_worker_id", defaultValue = "''") val parentWorkerId: String = "",
        @ColumnInfo(defaultValue = "0") val pid: Int = 0,
        @ColumnInfo(defaultValue = "-1") val uid: Int = -1,
        @ColumnInfo(name = "instance_id", defaultValue = "''") val instanceId: String = "",
        @ColumnInfo(name = "process_kind", defaultValue = "''") val processKind: String = "",
        @ColumnInfo(defaultValue = "0") val state: Int = 0,
        @ColumnInfo(name = "request_id", defaultValue = "''") val requestId: String = "",
        @ColumnInfo(name = "native_threads", defaultValue = "0") val nativeThreads: Int = 0,
    )

    @Entity(tableName = "containers")
    data class ContainerRow(
        @PrimaryKey val id: String,
        @ColumnInfo(name = "spec_json") val specJson: String,
        @ColumnInfo(defaultValue = "0") val status: Int = 0,
        @ColumnInfo(name = "exit_code", defaultValue = "0") val exitCode: Int = 0,
        @ColumnInfo(name = "sentry_worker_id", defaultValue = "''") val sentryWorkerId: String = "",
        @ColumnInfo(name = "logical_capacity", defaultValue = "0") val logicalCapacity: Long = 0,
    )

    @Dao
    abstract class Ledger {
        @Query("SELECT * FROM workers WHERE worker_id=:id") abstract fun worker(id: String): WorkerRow?
        @Query("SELECT * FROM workers ORDER BY rowid") abstract fun workers(): List<WorkerRow>
        @Query("SELECT * FROM containers WHERE id=:id") abstract fun container(id: String): ContainerRow?
        @Query("SELECT * FROM containers ORDER BY id") abstract fun containers(): List<ContainerRow>
        @Insert abstract fun insertWorker(row: WorkerRow)
        @Insert abstract fun insertContainer(row: ContainerRow)

        @Query("UPDATE workers SET state=:state WHERE worker_id=:id AND (:state=2 OR state<>2)")
        abstract fun workerState(id: String, state: Int): Int
        @Query("UPDATE workers SET pid=:pid WHERE worker_id=:id AND state<>2 AND (pid=0 OR pid=:pid)")
        abstract fun workerPid(id: String, pid: Int): Int
        @Query("UPDATE workers SET host_binding=:binding WHERE worker_id=:id AND state<>2")
        abstract fun hostBinding(id: String, binding: String): Int
        @Query("""UPDATE workers SET uid=:uid,pid=:pid,instance_id=:instance,process_kind=:kind
            WHERE worker_id=:id AND request_id=:request AND container_id=:container AND role=:role AND state<>2
            AND ((instance_id='' AND uid=-1 AND (pid=0 OR pid=:pid))
              OR (uid=:uid AND pid=:pid AND instance_id=:instance AND process_kind=:kind))""")
        abstract fun identity(id: String, request: String, container: String, role: String,
            instance: String, kind: String, uid: Int, pid: Int): Int

        @Query("UPDATE containers SET status=:next,exit_code=CASE WHEN :next=4 THEN :code ELSE exit_code END WHERE id=:id AND sentry_worker_id=:owner AND status IN (:expected)")
        abstract fun containerState(id: String, owner: String, expected: List<Int>, next: Int, code: Int): Int
        @Query("UPDATE containers SET status=:state,exit_code=CASE WHEN :state=4 THEN :code ELSE exit_code END WHERE id=:id AND sentry_worker_id=:owner")
        abstract fun recoveredState(id: String, owner: String, state: Int, code: Int): Int
        @Query("UPDATE containers SET logical_capacity=:capacity WHERE id=:id AND sentry_worker_id=:owner AND status<>4 AND logical_capacity=0")
        abstract fun setInitialCapacity(id: String, owner: String, capacity: Long): Int
        @Query("DELETE FROM containers WHERE id=:id AND sentry_worker_id=:owner")
        abstract fun deleteContainer(id: String, owner: String): Int
    }

    abstract fun ledger(): Ledger

    // The external Go tables keep their exact DDL. Room owns only management
    // entities; no destructive migration or compatibility path is installed.
    suspend fun removeCachePartition(containerId: String) = useWriterConnection { connection ->
        connection.withTransaction(SQLiteTransactionType.IMMEDIATE) {
            usePrepared("DELETE FROM native_cache_objects WHERE container_id=?") {
                it.bindText(1, containerId)
                it.step()
            }
        }
    }

    companion object {
        fun open(context: Context): RosettaDatabase = Room.databaseBuilder(
            context.applicationContext, RosettaDatabase::class.java, "rosetta.db")
            .setDriver(AndroidSQLiteDriver())
            .setJournalMode(JournalMode.WRITE_AHEAD_LOGGING)
            .addCallback(object : Callback() {
                override fun onCreate(connection: SQLiteConnection) {
                    execute(connection, "CREATE UNIQUE INDEX one_live_host_binding ON workers(host_binding) WHERE state<>2 AND host_binding<>''")
                    execute(connection, "CREATE TABLE IF NOT EXISTS native_cache_objects (container_id TEXT NOT NULL, group_key TEXT NOT NULL, object_key TEXT NOT NULL, relative_path TEXT NOT NULL, byte_size INTEGER NOT NULL CHECK(byte_size >= 0), last_access_ms INTEGER NOT NULL, PRIMARY KEY(container_id,group_key,object_key))")
                    execute(connection, "CREATE INDEX IF NOT EXISTS native_cache_objects_lru ON native_cache_objects(container_id,last_access_ms)")
                    execute(connection, "CREATE INDEX IF NOT EXISTS native_cache_objects_global_lru ON native_cache_objects(last_access_ms)")
                    execute(connection, "CREATE TABLE IF NOT EXISTS xattr_overlay (root_key TEXT NOT NULL, dev INTEGER NOT NULL, ino INTEGER NOT NULL, name TEXT NOT NULL, value BLOB, removed INTEGER NOT NULL CHECK(removed IN (0,1)), PRIMARY KEY(root_key,dev,ino,name))")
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

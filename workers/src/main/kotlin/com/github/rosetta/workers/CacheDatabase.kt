package com.github.rosetta.workers

import android.content.Context
import androidx.room.ColumnInfo
import androidx.room.Dao
import androidx.room.Database
import androidx.room.Entity
import androidx.room.Index
import androidx.room.Insert
import androidx.room.OnConflictStrategy
import androidx.room.PrimaryKey
import androidx.room.Query
import androidx.room.Room
import androidx.room.RoomDatabase
import androidx.sqlite.SQLiteConnection
import androidx.sqlite.db.SupportSQLiteDatabase
import androidx.sqlite.driver.SupportSQLiteConnection
import androidx.sqlite.execSQL
import com.github.rosetta.shim.CachedArtifact

@Database(
    entities = [CacheDatabase.PackageRow::class, CacheDatabase.UsageRow::class],
    version = 1,
    exportSchema = false,
)
internal abstract class CacheDatabase : RoomDatabase() {
    @Entity(
        tableName = "packages",
        indices = [
            Index(value = ["group_key", "content_key"], unique = true),
            Index(value = ["group_key", "id"]),
            Index(value = ["touched", "id"]),
        ],
    )
    class PackageRow(
        @PrimaryKey(autoGenerate = true) val id: Long = 0,
        @ColumnInfo(name = "group_key") val group: String,
        @ColumnInfo(name = "content_key") val key: String,
        val payload: ByteArray,
        val touched: Long,
    )

    @Entity(tableName = "usage")
    data class UsageRow(@PrimaryKey val id: Int = 1, val bytes: Long = 0, val packages: Int = 0)

    data class PackageSize(val id: Long, val bytes: Int)

    @Dao
    internal interface PackageDao {
        @Query("SELECT MAX(id) FROM packages WHERE group_key = :group")
        suspend fun lastId(group: String): Long?

        @Query(
            "SELECT id, content_key AS `key`, payload FROM packages " +
                "WHERE group_key = :group AND id > :afterId AND id <= :throughId ORDER BY id LIMIT :limit",
        )
        suspend fun load(
            group: String,
            afterId: Long,
            throughId: Long,
            limit: Int,
        ): List<CachedArtifact>

        @Query(
            "SELECT length(payload) FROM packages WHERE group_key = :group AND content_key = :key",
        )
        suspend fun size(group: String, key: String): Int?

        @Insert(onConflict = OnConflictStrategy.REPLACE)
        suspend fun publish(value: PackageRow): Long

        @Query(
            "SELECT id, length(payload) AS bytes FROM packages WHERE id != :published ORDER BY touched, id LIMIT 1",
        )
        suspend fun oldest(published: Long): PackageSize?

        @Query("SELECT id, length(payload) AS bytes FROM packages WHERE id IN (:ids)")
        suspend fun sizes(ids: List<Long>): List<PackageSize>

        @Query("DELETE FROM packages WHERE id = :id")
        suspend fun delete(id: Long)

        @Query("DELETE FROM packages WHERE id IN (:ids)")
        suspend fun delete(ids: List<Long>)

        @Query(
            "UPDATE packages SET touched = :time WHERE group_key = :group AND content_key = :key",
        )
        suspend fun touch(group: String, key: String, time: Long)

        @Query("SELECT id, bytes, packages FROM usage WHERE id = 1")
        suspend fun usage(): UsageRow?

        @Insert(onConflict = OnConflictStrategy.REPLACE)
        suspend fun saveUsage(usage: UsageRow)
    }

    abstract fun packages(): PackageDao

    companion object {
        const val NAME = "cache.db"
        const val MAX_WAL_BYTES = 16L * 1024 * 1024
        private const val MAX_DATABASE_BYTES = 320L * 1024 * 1024

        fun open(context: Context): CacheDatabase = Room.databaseBuilder(
            context.applicationContext,
            CacheDatabase::class.java,
            NAME,
        ).setJournalMode(JournalMode.WRITE_AHEAD_LOGGING)
            .addCallback(
                object : Callback() {
                    override fun onOpen(db: SupportSQLiteDatabase) =
                        configureWriter(SupportSQLiteConnection(db))
                },
            ).build()

        private fun configureWriter(connection: SQLiteConnection) {
            // The framework pool may run read-only statements on a secondary connection.
            // A write transaction pins the primary for these per-connection pragmas.
            connection.execSQL("BEGIN IMMEDIATE TRANSACTION")
            try {
                connection.execSQL("PRAGMA busy_timeout=25")
                connection.execSQL("PRAGMA wal_autocheckpoint=1024")
                connection.execSQL("PRAGMA journal_size_limit=$MAX_WAL_BYTES")
                val pageSize = connection.prepare("PRAGMA page_size").use {
                    check(it.step()) { "Missing SQLite page size for $NAME" }
                    it.getLong(0)
                }
                connection.execSQL("PRAGMA max_page_count=${MAX_DATABASE_BYTES / pageSize}")
            } finally {
                connection.execSQL("END TRANSACTION")
            }
        }
    }
}

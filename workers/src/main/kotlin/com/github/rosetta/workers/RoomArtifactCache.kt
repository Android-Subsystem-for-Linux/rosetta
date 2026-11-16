package com.github.rosetta.workers

import android.content.Context
import android.database.sqlite.SQLiteException
import androidx.room.Transactor.SQLiteTransactionType
import androidx.room.useWriterConnection
import com.github.rosetta.shim.ArtifactCacheException
import com.github.rosetta.shim.ArtifactCachePage
import com.github.rosetta.shim.ArtifactCacheStore
import java.io.File

internal class RoomArtifactCache(
    context: Context,
    private val maxBytes: Long = MAX_BYTES,
    private val maxPackages: Int = MAX_PACKAGES,
) : ArtifactCacheStore,
    AutoCloseable {
    private val database = lazy { CacheDatabase.open(context) }
    private val wal by lazy {
        File(context.getDatabasePath(CacheDatabase.NAME).path + "-wal")
    }

    override suspend fun load(group: String, afterId: Long, throughId: Long?): ArtifactCachePage =
        storage("load group=$group after=$afterId") {
            val packages = database.value.packages()
            val end = throughId ?: packages.lastId(group) ?: 0L
            ArtifactCachePage(end, packages.load(group, afterId, end, PAGE_SIZE))
        }

    override suspend fun store(group: String, key: String, payload: ByteArray) =
        storage("store group=$group key=$key bytes=${payload.size}") {
            require(
                group.length == KEY_LENGTH && key.length == KEY_LENGTH &&
                    payload.size in 1..MAX_PACKAGE,
            ) {
                "Expected two $KEY_LENGTH-character keys and 1..$MAX_PACKAGE bytes"
            }
            write { publish(group, key, payload) }
        }

    override suspend fun touch(group: String, key: String) =
        storage("touch group=$group key=$key") {
            write { touch(group, key, System.currentTimeMillis()) }
        }

    override suspend fun remove(ids: List<Long>) = storage("remove ids=$ids") {
        write {
            val removed = sizes(ids)
            if (removed.isNotEmpty()) {
                val usage = checkNotNull(usage()) { "Missing usage for stored Artifact rows" }
                delete(ids)
                val bytes = usage.bytes - removed.sumOf { it.bytes }
                saveUsage(usage.copy(bytes = bytes, packages = usage.packages - removed.size))
            }
        }
    }

    private suspend fun CacheDatabase.PackageDao.publish(
        group: String,
        key: String,
        payload: ByteArray,
    ) {
        val previous = size(group, key)
        val usage = usage() ?: CacheDatabase.UsageRow()
        var bytes = usage.bytes + payload.size - (previous ?: 0)
        var packages = usage.packages + if (previous == null) 1 else 0
        // Replacement gets a fresh id so rejecting an old read cannot delete a newer package.
        val id = publish(
            CacheDatabase.PackageRow(
                group = group,
                key = key,
                payload = payload,
                touched = System.currentTimeMillis(),
            ),
        )
        while (bytes > maxBytes || packages > maxPackages) {
            val victim = oldest(id) ?: throw ArtifactCacheException.Storage(
                "Cannot fit package id=$id into $maxBytes bytes and $maxPackages rows",
            )
            delete(victim.id)
            bytes -= victim.bytes
            packages--
        }
        saveUsage(usage.copy(bytes = bytes, packages = packages))
    }

    private suspend fun write(action: suspend CacheDatabase.PackageDao.() -> Unit) {
        val db = database.value
        db.useWriterConnection { connection ->
            if (wal.length() >= CacheDatabase.MAX_WAL_BYTES) {
                connection.usePrepared("PRAGMA wal_checkpoint(TRUNCATE)") { statement ->
                    check(statement.step() && statement.getLong(0) == 0L) {
                        "SQLite WAL checkpoint is busy"
                    }
                }
            }
            connection.withTransaction(SQLiteTransactionType.IMMEDIATE) { action(db.packages()) }
        }
    }

    private inline fun <T> storage(operation: String, action: () -> T): T = try {
        action()
    } catch (error: SQLiteException) {
        throw ArtifactCacheException.Storage(
            "cache.db $operation: ${error.message ?: error.javaClass.simpleName}",
        )
            .apply { initCause(error) }
    }

    override fun close() {
        if (database.isInitialized()) database.value.close()
    }

    companion object {
        private const val KEY_LENGTH = 32
        private const val MAX_BYTES = 256L * 1024 * 1024
        private const val MAX_PACKAGES = 16_384
        private const val MAX_PACKAGE = 1024 * 1024
        private const val PAGE_SIZE = 8
    }
}

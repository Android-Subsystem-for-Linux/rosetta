package com.github.rosetta.workers

import android.content.Context
import android.content.ContextWrapper
import androidx.room.Transactor.SQLiteTransactionType
import androidx.room.useWriterConnection
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.shim.ArtifactCacheException
import java.io.File
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class RoomArtifactCacheTest {
    @Test fun sharedBudgetAccountsForReplacementAndRemoval() = runBlocking {
        withCacheDirectory { context ->
            RoomArtifactCache(context, maxBytes = 6, maxPackages = 2).use { first ->
                RoomArtifactCache(context, maxBytes = 6, maxPackages = 2).use { second ->
                    first.store(GROUP_A, KEY_A, byteArrayOf(1))
                    val original = second.load(GROUP_A, 0, null).artifacts.single()
                    second.store(GROUP_B, KEY_B, byteArrayOf(2, 2))
                    val grown = byteArrayOf(3, 3, 3, 3)
                    second.store(GROUP_A, KEY_A, grown)
                    val replacement = first.load(GROUP_A, 0, null).artifacts.single()
                    assertNotEquals(original.id, replacement.id)
                    assertArrayEquals(grown, replacement.payload)
                    first.remove(listOf(original.id))

                    first.store(GROUP_A, KEY_C, byteArrayOf(4))
                    assertTrue(second.load(GROUP_B, 0, null).artifacts.isEmpty())
                    second.store(GROUP_A, KEY_A, byteArrayOf(5))
                    val rows = first.load(GROUP_A, 0, null).artifacts
                    assertEquals(listOf(KEY_C, KEY_A), rows.map { it.key })
                    second.remove(listOf(rows.first().id))
                    first.store(GROUP_B, KEY_B, grown)
                }
            }
            RoomArtifactCache(context).use { reopened ->
                assertArrayEquals(
                    byteArrayOf(5),
                    reopened.load(GROUP_A, 0, null).artifacts.single().payload,
                )
                assertArrayEquals(
                    byteArrayOf(3, 3, 3, 3),
                    reopened.load(GROUP_B, 0, null).artifacts.single().payload,
                )
            }
        }
    }

    @Test fun failedPublicationRollsBackReplacementAndEviction() = runBlocking {
        withCacheDirectory { context ->
            RoomArtifactCache(context, maxBytes = 5, maxPackages = 3).use { cache ->
                val original = byteArrayOf(1, 2, 3)
                cache.store(GROUP_A, KEY_A, original)
                cache.store(GROUP_B, KEY_B, byteArrayOf(6))
                val failure = runCatching {
                    cache.store(GROUP_A, KEY_A, ByteArray(6))
                }.exceptionOrNull()
                assertTrue(failure is ArtifactCacheException.Storage)
                assertArrayEquals(original, cache.load(GROUP_A, 0, null).artifacts.single().payload)
                assertArrayEquals(
                    byteArrayOf(6),
                    cache.load(GROUP_B, 0, null).artifacts.single().payload,
                )
                cache.store(GROUP_A, KEY_C, byteArrayOf(7))
                assertEquals(
                    listOf(KEY_A, KEY_C),
                    cache.load(GROUP_A, 0, null).artifacts.map {
                        it.key
                    },
                )
                assertEquals(KEY_B, cache.load(GROUP_B, 0, null).artifacts.single().key)
            }
        }
    }

    @Test fun pagesStopAtTheFirstReadBoundary() = runBlocking {
        withCacheDirectory { context ->
            RoomArtifactCache(context).use { cache ->
                val keys = (1..12).map { it.toString().padStart(32, '0') }
                keys.forEach { cache.store(GROUP_A, it, byteArrayOf(1)) }
                val first = cache.load(GROUP_A, 0, null)
                assertEquals(keys.take(8), first.artifacts.map { it.key })
                cache.store(GROUP_A, KEY_A, byteArrayOf(2))
                val next = cache.load(GROUP_A, first.artifacts.last().id, first.throughId)
                assertEquals(keys.drop(8), next.artifacts.map { it.key })
                val latest = cache.load(GROUP_A, next.artifacts.last().id, null)
                assertEquals(KEY_A, latest.artifacts.single().key)
            }
        }
    }

    @Test fun mainFileBudgetAppliesToThePlatformWriter() = runBlocking {
        withCacheDirectory { context ->
            val database = CacheDatabase.open(context)
            try {
                database.useWriterConnection { writer ->
                    writer.withTransaction(SQLiteTransactionType.IMMEDIATE) {
                        val pageSize = usePrepared("PRAGMA page_size") {
                            assertTrue(it.step())
                            it.getLong(0)
                        }
                        val maxPages = usePrepared("PRAGMA max_page_count") {
                            assertTrue(it.step())
                            it.getLong(0)
                        }
                        assertEquals(320L * 1024 * 1024, pageSize * maxPages)
                    }
                }
            } finally {
                database.close()
            }
        }
    }

    private suspend fun withCacheDirectory(action: suspend (Context) -> Unit) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = kotlin.io.path.createTempDirectory(app.cacheDir.toPath()).toFile()
        val context = object : ContextWrapper(app) {
            override fun getApplicationContext(): Context = this

            override fun getDatabasePath(name: String): File = File(directory, name)
        }
        try {
            action(context)
        } finally {
            directory.deleteRecursively()
        }
    }

    companion object {
        private val GROUP_A = "a".repeat(32)
        private val GROUP_B = "b".repeat(32)
        private val KEY_A = "1".repeat(32)
        private val KEY_B = "2".repeat(32)
        private val KEY_C = "3".repeat(32)
    }
}

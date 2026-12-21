package com.github.asl.sys.core

import android.os.ParcelFileDescriptor
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SentryEndpointTest {
    private class FakePfd(private val rawFd: Int, private val failDetach: Boolean = false) :
        ParcelFileDescriptor(null) {
        var detached: Boolean = false
            private set
        var closed: Boolean = false
            private set

        override fun detachFd(): Int {
            if (failDetach) throw IllegalStateException("fd already closed")
            detached = true
            return rawFd
        }

        override fun close() {
            closed = true
        }
    }

    @Test
    fun prepareFailureDoesNotDetachAndClosesAllStdio() = runBlocking {
        val stdin = FakePfd(10)
        val stdout = FakePfd(11)
        val stderr = FakePfd(12)
        val closedRaw = mutableListOf<Int>()
        var actionCalled = false

        val err = runCatching {
            SentryEndpoint.withDetachedStdio<Unit, Unit>(
                stdio = arrayOf(stdin, stdout, stderr),
                prepare = { error("not initialized") },
                closeDetached = { if (it >= 0) closedRaw += it },
            ) { _, _, _, _ ->
                actionCalled = true
            }
        }.exceptionOrNull()

        assertTrue(err is IllegalStateException)
        assertFalse(actionCalled)
        assertTrue(closedRaw.isEmpty())
        assertFalse(stdin.detached)
        assertFalse(stdout.detached)
        assertFalse(stderr.detached)
        assertTrue(stdin.closed)
        assertTrue(stdout.closed)
        assertTrue(stderr.closed)
    }

    @Test
    fun partialDetachFailureClosesPreviouslyDetachedRawFds() = runBlocking {
        val stdin = FakePfd(20)
        val stdout = FakePfd(21, failDetach = true)
        val stderr = FakePfd(22)
        val closedRaw = mutableListOf<Int>()
        var actionCalled = false

        val err = runCatching {
            SentryEndpoint.withDetachedStdio(
                stdio = arrayOf(stdin, stdout, stderr),
                prepare = { "native-handle" },
                closeDetached = { if (it >= 0) closedRaw += it },
            ) { _, _, _, _ ->
                actionCalled = true
            }
        }.exceptionOrNull()

        assertTrue(err is IllegalStateException)
        assertFalse(actionCalled)
        assertEquals(listOf(20), closedRaw)
        assertTrue(stdin.detached)
        assertFalse(stderr.detached)
        assertTrue(stdin.closed)
        assertTrue(stdout.closed)
        assertTrue(stderr.closed)
    }

    @Test
    fun successfulDetachTransfersOwnershipToAction() = runBlocking {
        val stdin = FakePfd(30)
        val stdout = FakePfd(31)
        val stderr = FakePfd(32)
        val closedRaw = mutableListOf<Int>()
        var observed = listOf<Long>()

        val result = SentryEndpoint.withDetachedStdio(
            stdio = arrayOf(stdin, stdout, stderr),
            prepare = { "native-handle" },
            closeDetached = { if (it >= 0) closedRaw += it },
        ) { handle, inFd, outFd, errFd ->
            observed = listOf(inFd, outFd, errFd)
            "$handle:ok"
        }

        assertEquals("native-handle:ok", result)
        assertEquals(listOf(30L, 31L, 32L), observed)
        assertTrue(closedRaw.isEmpty())
        assertTrue(stdin.closed)
        assertTrue(stdout.closed)
        assertTrue(stderr.closed)
    }
}

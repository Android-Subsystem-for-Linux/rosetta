package com.github.asl.foundation

import java.io.IOException
import java.net.SocketException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class UnixSocketUtilsTest {
    @Test
    fun errorClassifiersDetectBionicAndGlibcMessages() {
        assertTrue(IOException("Try again").isWouldBlock())
        assertTrue(IOException("Resource temporarily unavailable").isWouldBlock())
        assertFalse(IOException("Connection reset by peer").isWouldBlock())

        assertTrue(IOException("Try again").isTransientAcceptError())
        assertTrue(IOException("Interrupted system call").isTransientAcceptError())
        assertTrue(IOException("Software caused connection abort").isTransientAcceptError())
        assertFalse(IOException("Bad file descriptor").isTransientAcceptError())
    }

    @Test
    fun unconnectedSocketStoresAndValidatesSoLingerAndRejectsPendingQuery() {
        val socket = UnixSocket.newInstance()
        assertEquals(-1, socket.soLinger)

        socket.setSoLinger(true, 3)
        assertEquals(3, socket.soLinger)

        socket.setSoLinger(false, -1)
        assertEquals(-1, socket.soLinger)

        assertThrows(IllegalArgumentException::class.java) {
            socket.setSoLinger(true, -1)
        }
        assertThrows(SocketException::class.java) {
            socket.pendingOutputBytes()
        }

        socket.close()
        assertThrows(SocketException::class.java) {
            socket.setSoLinger(true, 1)
        }
    }
}

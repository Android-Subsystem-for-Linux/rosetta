package com.github.asl.foundation.uds

import android.os.Process
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.net.SocketException
import java.net.SocketTimeoutException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class UnixSocketLifecycleTest {
    @Test
    fun closingListenerUnblocksAccept() {
        val name = "asl.uds.test.${Process.myPid()}.${System.nanoTime()}"
        val listener = UnixServerSocket.newInstance()
        listener.bind(UnixAddress.ofAbstract(name))
        val finished = CountDownLatch(1)
        val unexpected = AtomicReference<Throwable?>()
        val waiter = thread(isDaemon = true) {
            try {
                listener.accept()
                unexpected.set(AssertionError("关闭后 accept 意外返回连接"))
            } catch (_: SocketException) {
                // close 唤醒 accept 的预期结果。
            } catch (error: Throwable) {
                unexpected.set(error)
            } finally {
                finished.countDown()
            }
        }
        Thread.sleep(50)
        listener.close()
        assertTrue("关闭监听后 accept 未及时结束", finished.await(1, TimeUnit.SECONDS))
        waiter.join(500)
        assertNull(unexpected.get())
    }

    @Test
    fun soLingerAndPendingOutputBytesWorkOnConnectedSocket() {
        val address = UnixAddress.ofAbstract(
            "asl.uds.linger.${Process.myPid()}.${System.nanoTime()}",
        )
        UnixServerSocket.newInstance().use { server ->
            server.bind(address)
            server.soTimeout = 2_000
            val accepted = AtomicReference<UnixSocket?>()
            val serverError = AtomicReference<Throwable?>()
            val acceptThread = thread(isDaemon = true) {
                try {
                    accepted.set(server.accept() as UnixSocket)
                } catch (error: Throwable) {
                    serverError.set(error)
                }
            }
            UnixSocket.newInstance().use { client ->
                client.setSoLinger(true, 2)
                client.connect(address, 2_000)
                acceptThread.join(2_000)
                assertNull(serverError.get())
                val peer = requireNotNull(accepted.get())
                peer.use {
                    assertEquals(2, client.soLinger)
                    client.setSoLinger(false, 0)
                    assertEquals(-1, client.soLinger)
                    client.setSoLinger(true, 1)
                    assertEquals(1, client.soLinger)

                    assertEquals(0, client.pendingOutputBytes())
                    val payload = ByteArray(512) { it.toByte() }
                    client.getOutputStream().write(payload)
                    client.getOutputStream().flush()
                    val queued = client.pendingOutputBytes()
                    assertTrue(
                        "expected TIOCOUTQ >= ${payload.size}, got $queued",
                        queued >= payload.size,
                    )

                    val drained = ByteArray(payload.size)
                    var read = 0
                    while (read < drained.size) {
                        val n = peer.getInputStream().read(drained, read, drained.size - read)
                        assertTrue("unexpected EOF at $read", n > 0)
                        read += n
                    }
                    assertArrayEquals(payload, drained)
                    assertEquals(0, client.pendingOutputBytes())
                }
            }
        }
    }

    @Test
    fun acceptTimesOutCleanlyOnNonBlockingListener() {
        val address = UnixAddress.ofAbstract(
            "asl.uds.timeout.${Process.myPid()}.${System.nanoTime()}",
        )
        UnixServerSocket.newInstance().use { server ->
            server.bind(address)
            server.soTimeout = 100
            assertThrows(SocketTimeoutException::class.java) {
                server.accept().close()
            }
        }
    }
}

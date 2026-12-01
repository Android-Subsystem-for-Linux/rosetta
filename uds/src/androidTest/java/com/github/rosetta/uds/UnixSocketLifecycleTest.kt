package com.github.rosetta.uds

import android.os.Process
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.net.SocketException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class UnixSocketLifecycleTest {
    @Test
    fun closingListenerUnblocksAccept() {
        val name = "rosetta.uds.test.${Process.myPid()}.${System.nanoTime()}"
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
}

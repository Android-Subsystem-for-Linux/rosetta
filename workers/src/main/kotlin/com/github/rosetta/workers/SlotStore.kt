/* 每个槽位有短期认领锁和进程终身持有的所有权锁；内容文件只用于归因。 */
package com.github.rosetta.workers

import android.util.Log
import com.github.rosetta.workers.spawn.v1.SlotProto
import kotlinx.coroutines.delay
import java.io.File
import java.nio.channels.FileChannel
import java.nio.channels.FileLock
import java.nio.channels.OverlappingFileLockException
import java.nio.file.StandardOpenOption
import java.util.concurrent.atomic.AtomicBoolean

typealias SlotContent = SlotProto.SlotContent

object SlotStore {

    private const val TAG = "SlotStore"
    const val COUNT = 512

    @Volatile
    private var dir: File? = null
    private val localClaims = mutableSetOf<Int>()
    private val localOwners = mutableSetOf<Int>()

    /** 初始化(filesDir 根;每进程幂等)。 */
    @Synchronized
    fun init(filesDir: File): File {
        dir?.let { return it }
        val d = File(filesDir, "rosetta/slots")
        d.mkdirs()
        dir = d
        return d
    }

    private fun dir(): File = dir ?: error("SlotStore 未 init")

    private fun claimFile(n: Int) = File(dir(), "$n.claim.lock")
    private fun ownerFile(n: Int) = File(dir(), "$n.owner.lock")
    private fun contentFile(n: Int) = File(dir(), "$n.pb")

    /** 持有期间不能关闭同一锁文件的其他描述符。 */
    class SlotLock(
        private val channel: FileChannel,
        private val lock: FileLock,
        private val onRelease: () -> Unit = {},
    ) {
        private val released = AtomicBoolean(false)

        fun release() {
            if (!released.compareAndSet(false, true)) return
            runCatching { lock.release() }
            runCatching { channel.close() }
            onRelease()
        }
    }

    private fun tryLock(file: File, onRelease: () -> Unit = {}): SlotLock? {
        val ch = FileChannel.open(file.toPath(),
            StandardOpenOption.READ, StandardOpenOption.WRITE,
            StandardOpenOption.CREATE)
        return try {
            val l = ch.tryLock() ?: run {
                ch.close(); return null
            }
            SlotLock(ch, l, onRelease)
        } catch (e: OverlappingFileLockException) {
            ch.close(); null
        } catch (e: Exception) {
            Log.w(TAG, "tryLock(${file.name}): $e")
            runCatching { ch.close() }
            throw e
        }
    }

    /** 认领者持有，直到 worker 持有所有权锁并写下匹配内容。 */
    @Synchronized
    fun tryClaimLock(n: Int): SlotLock? {
        if (n in localClaims) return null
        val lock = tryLock(claimFile(n)) {
            synchronized(this) { localClaims.remove(n) }
        } ?: return null
        localClaims.add(n)
        return lock
    }

    /** 回收路径要与点火路径串行，避免把新进程误认为旧内容的所有者。 */
    suspend fun awaitClaimLock(n: Int, budgetMs: Long): SlotLock? {
        val deadline = System.nanoTime() + budgetMs * 1_000_000
        while (System.nanoTime() < deadline) {
            tryClaimLock(n)?.let { return it }
            delay(20)
        }
        return null
    }

    /** 每个 worker 进程持有到退出；本进程禁止再次打开自己的锁文件。 */
    @Synchronized
    fun tryOwnerLock(n: Int): SlotLock? {
        if (n in localOwners) return null
        val lock = tryLock(ownerFile(n)) {
            synchronized(this) { localOwners.remove(n) }
        } ?: return null
        localOwners.add(n)
        return lock
    }

    /** 只有所有权锁空闲时，内容文件才可视为陈旧。 */
    fun isOwnerFree(n: Int): Boolean {
        val l = tryOwnerLock(n) ?: return false
        l.release()
        return true
    }

    /** 写入者已持有所有权锁；同目录 rename 使读者看见完整的 proto。 */
    fun writeContent(n: Int, c: SlotContent) {
        val f = contentFile(n)
        val tmp = File(dir(), "$n.pb.tmp")
        tmp.writeBytes(c.toByteArray())
        if (!tmp.renameTo(f)) {
            throw java.io.IOException("槽 $n 内容文件无法提交")
        }
    }

    /** 读内容文件(原子 rename 保证完整帧;坏帧 = null)。 */
    fun readContent(n: Int): SlotContent? {
        val f = contentFile(n)
        if (!f.isFile) return null
        return runCatching {
            SlotProto.SlotContent.parseFrom(f.readBytes())
        }.getOrNull()
    }

    /** 匹配请求才算完成交接；其他请求先绑定同一服务时立即失败。 */
    suspend fun awaitContent(n: Int, requestId: String, budgetMs: Long, stepMs: Long = 20): Boolean {
        val deadline = System.nanoTime() + budgetMs * 1_000_000
        while (System.nanoTime() < deadline) {
            val c = readContent(n)
            if (c != null && c.requestId.isNotEmpty()) {
                return c.requestId == requestId
            }
            delay(stepMs)
        }
        return false
    }

    /** 删内容文件(收割的清账步:陈旧件不留)。 */
    fun deleteContent(n: Int) {
        contentFile(n).delete()
    }
}

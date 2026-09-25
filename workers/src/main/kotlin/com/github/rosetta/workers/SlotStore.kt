/*
 * SlotStore.kt —— spawn 认领协议 v3 的槽位文件原语(worker-
 * lifecycle.md §2.2;唯一不变式:一槽一锁,锁在谁手谁是 owner;
 * 归因 = 内容文件 request_id 比对)。
 *
 * 槽位对:<filesDir>/rosetta/slots/<N>.lock(锁身份;持久)与
 * <N>.pb(内容 = spawn/v1 SlotContent proto 二进制;每 boot 覆写,
 * write-tmp+rename 原子替换,0600;禁手写 JSON 模型)。
 * 锁 = FileChannel.tryLock(fcntl 跨进程;进程死 = 内核释放)。
 * 并发正确性全由系统特性仲裁(flock/进程内 CAS/原子 rename),
 * 算法面只剩顺序执行。
 */
package com.github.rosetta.workers

import android.util.Log
import com.github.rosetta.workers.spawn.v1.SlotProto
import kotlinx.coroutines.delay
import java.io.File
import java.nio.channels.FileChannel
import java.nio.channels.FileLock
import java.nio.channels.OverlappingFileLockException
import java.nio.file.StandardOpenOption

typealias SlotContent = SlotProto.SlotContent

object SlotStore {

    private const val TAG = "SlotStore"
    const val COUNT = 512

    @Volatile
    private var dir: File? = null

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

    private fun lockFile(n: Int) = File(dir(), "$n.lock")
    private fun contentFile(n: Int) = File(dir(), "$n.pb")

    /** 槽锁句柄(channel + lock;释放 = close 两连)。 */
    class SlotLock(
        private val channel: FileChannel,
        private val lock: FileLock,
    ) {
        fun release() {
            runCatching { lock.release() }
            runCatching { channel.close() }
        }
    }

    /** 非阻塞抢槽锁(得手 = 本进程 owner;未得 = null——他者持锁)。 */
    fun tryLock(n: Int): SlotLock? {
        val ch = FileChannel.open(lockFile(n).toPath(),
            StandardOpenOption.READ, StandardOpenOption.WRITE,
            StandardOpenOption.CREATE)
        return try {
            val l = ch.tryLock() ?: run {
                ch.close(); return null
            }
            SlotLock(ch, l)
        } catch (e: OverlappingFileLockException) {
            // 同进程已持 = 自槽跳过(伴随 spawn 的进程恒自锁本槽,顺扫
            // 必撞——常态,非异常);按占用论(null)。
            ch.close(); null
        } catch (e: Exception) {
            Log.w(TAG, "tryLock($n): $e")
            runCatching { ch.close() }
            null
        }
    }

    /** 重试抢槽(worker 自锁用;点火者释放即得)。协程挂起,
     * 不占线程。 */
    suspend fun lockRetry(n: Int, budgetMs: Long, stepMs: Long = 25): SlotLock? {
        val deadline = System.nanoTime() + budgetMs * 1_000_000
        while (System.nanoTime() < deadline) {
            tryLock(n)?.let { return it }
            delay(stepMs)
        }
        return null
    }

    /** 锁空判定(收割用:NB 得手 = 无活 owner;顺带即释)。 */
    fun isFree(n: Int): Boolean {
        val l = tryLock(n) ?: return false
        l.release()
        return true
    }

    /** 写内容文件(proto 二进制;write-tmp + rename 原子替换,
     * 0600)。 */
    fun writeContent(n: Int, c: SlotContent) {
        val f = contentFile(n)
        val tmp = File(dir(), "$n.pb.tmp")
        tmp.writeBytes(c.toByteArray())
        tmp.setReadable(false, false)
        tmp.setWritable(false, false)
        tmp.setReadable(true, true)
        tmp.setWritable(true, true)
        if (!tmp.renameTo(f)) {
            // renameTo 失败 = fail-loud(内容缺席会让点火者超时换槽,
            // 本进程成孤儿——显式日志)
            Log.e(TAG, "writeContent($n): rename 失败")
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

    /** 等内容文件出现**且 request_id 匹配**(点火者比对臂;rename
     * 原子性 = 读者恒见完整帧;协程挂起,不占线程)。
     * **异邦帧即时败**:点火前已有异邦内容预检(跳槽不绑),故等待
     * 期出现的异邦帧只可能是**活僵尸迟到 boot 抢占本 service 实例**
     * (其 bind 先到,roleAssigned CAS 被它消费——本 claim 的 bind
     * 已恒为无操作,再等 15s 也是空持;即时败 = 点火者立即换槽,
     * 毒化槽零时间成本,实测两路认领撞槽双输在案)。僵尸自锁在 =
     * 锁占用,预检 tryLock 已拒。
     * 返回:true=匹配;false=异邦帧或预算尽。 */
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

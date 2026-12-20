package buildtools.gobind.tests

import buildtools.gobind.sample.sample.RichRecord
import buildtools.gobind.sample.sample.driveConcurrentCallbacks
import buildtools.gobind.sample.sample.echoBytes
import buildtools.gobind.sample.sample.makeStreamDescriptors
import buildtools.gobind.sample.sample.newBox
import buildtools.gobind.sample.sample.roundTripRecord
import buildtools.gobind.sample.samplebase.CombinedHost
import buildtools.gobind.sample.samplebase.MetaRecord
import java.lang.management.ManagementFactory
import java.util.Locale
import kotlinx.coroutines.runBlocking

/** Manual host microbenchmark comparing gobind transport latency (ns/op) and allocation (B/op). */
object GobindBenchmark {
    private const val WARMUP_ITERS = 10_000
    private const val MEASURE_ITERS = 50_000
    private const val LARGE_ITERS = 5_000
    private const val ASYNC_ITERS = 10_000

    private val threadMxBean =
        ManagementFactory.getThreadMXBean() as? com.sun.management.ThreadMXBean

    @JvmStatic
    fun main(args: Array<String>) {
        val box = newBox("bench", 42L)
        try {
            val bytes64 = ByteArray(64) { it.toByte() }
            val bytes64k = ByteArray(64 * 1024) { (it and 0xFF).toByte() }
            val richRec = RichRecord(
                meta = MetaRecord(label = "container-meta-01", version = 7u),
                payload = bytes64,
                flags = 0x1234u,
                seq = 999uL,
            )
            var sink = 0L

            sink += measure("sync_scalar_value", MEASURE_ITERS) {
                box.value()
            }
            sink += measure("sync_record_16b", MEASURE_ITERS) {
                makeStreamDescriptors(11, 12, 64, 4096).slotBytes.toLong()
            }
            sink += measure("sync_string_return", MEASURE_ITERS) {
                box.cpuFeatures().length.toLong()
            }
            sink += measure("sync_bytes_64b", MEASURE_ITERS) {
                echoBytes(bytes64).size.toLong()
            }
            sink += measure("sync_bytes_64kb", LARGE_ITERS) {
                echoBytes(bytes64k).size.toLong()
            }
            sink += measure("sync_rich_record", MEASURE_ITERS) {
                roundTripRecord(richRec).seq.toLong()
            }
            sink += runBlocking {
                measureSuspend("async_scalar_add", ASYNC_ITERS) {
                    box.addAsync(1L)
                }
            }
            val host = object : CombinedHost {
                override suspend fun readLabel(key: String): String = "label:$key"

                override fun writeTag(tag: String) {
                    if (tag.isEmpty()) error("empty tag")
                }
            }
            sink += runBlocking {
                // Warmup callbacks.
                driveConcurrentCallbacks(host, workers = 1, iters = 500)
                val t0 = System.nanoTime()
                val done = driveConcurrentCallbacks(host, workers = 1, iters = 2_000)
                val elapsedNs = System.nanoTime() - t0
                val nsPerPair = elapsedNs.toDouble() / done.toDouble()
                println(
                    String.format(
                        Locale.US,
                        "%-24s %10.1f ns/pair  (sync+async cb x %d)",
                        "cb_sync_plus_async",
                        nsPerPair,
                        done,
                    ),
                )
                done
            }
            println("sink=$sink")
        } finally {
            box.close()
        }
    }

    private fun currentThreadAllocatedBytes(): Long =
        threadMxBean?.getThreadAllocatedBytes(Thread.currentThread().threadId()) ?: -1L

    private inline fun measure(name: String, iters: Int, block: () -> Long): Long {
        var acc = 0L
        repeat(WARMUP_ITERS.coerceAtMost(iters)) {
            acc += block()
        }
        val allocBefore = currentThreadAllocatedBytes()
        val t0 = System.nanoTime()
        repeat(iters) {
            acc += block()
        }
        val elapsedNs = System.nanoTime() - t0
        val allocAfter = currentThreadAllocatedBytes()
        val nsPerOp = elapsedNs.toDouble() / iters.toDouble()
        val bytesPerOp = if (allocBefore >= 0L && allocAfter >= allocBefore) {
            (allocAfter - allocBefore).toDouble() / iters.toDouble()
        } else {
            -1.0
        }
        println(
            String.format(
                Locale.US,
                "%-24s %10.1f ns/op  %9.1f B/op  (iters=%d)",
                name,
                nsPerOp,
                bytesPerOp,
                iters,
            ),
        )
        return acc
    }

    private suspend inline fun measureSuspend(
        name: String,
        iters: Int,
        crossinline block: suspend () -> Long,
    ): Long {
        var acc = 0L
        repeat(2_000.coerceAtMost(iters)) {
            acc += block()
        }
        val allocBefore = currentThreadAllocatedBytes()
        val t0 = System.nanoTime()
        repeat(iters) {
            acc += block()
        }
        val elapsedNs = System.nanoTime() - t0
        val allocAfter = currentThreadAllocatedBytes()
        val nsPerOp = elapsedNs.toDouble() / iters.toDouble()
        val bytesPerOp = if (allocBefore >= 0L && allocAfter >= allocBefore) {
            (allocAfter - allocBefore).toDouble() / iters.toDouble()
        } else {
            -1.0
        }
        println(
            String.format(
                Locale.US,
                "%-24s %10.1f ns/op  %9.1f B/op  (iters=%d)",
                name,
                nsPerOp,
                bytesPerOp,
                iters,
            ),
        )
        return acc
    }
}

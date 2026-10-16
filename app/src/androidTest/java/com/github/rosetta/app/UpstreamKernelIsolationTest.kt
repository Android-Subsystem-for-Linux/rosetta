package com.github.rosetta.app

import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertTrue
import org.junit.Test

/** Upstream one_sandbox=False targets: a new Kernel per case, without a shell JVM per case. */
class UpstreamKernelIsolationTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val outputRoot = File(context.filesDir, "upstream-fixtures")

    @Test fun isolatedTargets() = runBlocking(Dispatchers.IO) {
        val arguments = InstrumentationRegistry.getArguments()
        val supported = setOf("cgroup_test", "socket_inet_loopback_isolated_test")
        val targets = requireNotNull(arguments.getString("isolatedTargets")).split(',')
        val jobs = requireNotNull(arguments.getString("jobs")).toInt()
        require(targets.isNotEmpty() && targets.all { it in supported } && jobs in 1..2)
        UpstreamGuest.withSupervisor(context) { guest ->
            val failures = targets.filter { target ->
                !Target(guest, target, jobs, arguments.getString("gtestFilter")).run()
            }
            assertTrue(
                "Failed isolated targets: $failures; evidence: $outputRoot",
                failures.isEmpty(),
            )
        }
    }

    private inner class Target(
        private val guest: UpstreamGuest,
        private val target: String,
        private val jobs: Int,
        private val filter: String?,
    ) {
        private val started = System.nanoTime()
        private val deadline = started + 600.seconds.inWholeNanoseconds
        private val directory = File(outputRoot, target).also { it.mkdirs() }
        private val expected = mutableListOf<String>()
        private val completed = mutableListOf<String>()
        private val failed = mutableListOf<String>()
        private val runs = mutableListOf<JSONObject>()
        private val errors = mutableListOf<String>()
        private val active = AtomicInteger()
        private val peak = AtomicInteger()
        private var rc = 0

        // One guest failure still needs a result and must preserve later targets.
        @Suppress("TooGenericExceptionCaught")
        suspend fun run(): Boolean {
            try {
                val spec = spec(filter).apply {
                    getJSONObject("process").getJSONArray("args").put("--gtest_list_tests")
                }
                val listing = guest.run(spec, File(directory, "list"), deadline)
                check(listing.rc == 0) { "enumeration rc=${listing.rc}: ${listing.error}" }
                expected += UpstreamGuest.parseCases(listing.text)
                check(expected.isNotEmpty()) { "no active GTest cases" }
                executeCases()
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                errors += error.stackTraceToString()
                rc = 1
            }
            return report()
        }

        private fun report(): Boolean {
            val missing = expected.toSet() - completed.toSet()
            val duplicates = completed.groupingBy { it }.eachCount().filterValues { it > 1 }.keys
            val unexpected = completed.toSet() - expected.toSet()
            val incomplete = listOf(missing, duplicates, unexpected, errors).any { it.isNotEmpty() }
            if (incomplete && rc == 0) rc = 1
            if (System.nanoTime() >= deadline) rc = 124
            val report = JSONObject().put("target", target).put("rc", rc)
                .put("elapsed_seconds", (System.nanoTime() - started) / 1e9)
                .put("expected", JSONArray(expected)).put("completed", JSONArray(completed))
                .put("failed", JSONArray(failed)).put("missing", JSONArray(missing.toList()))
                .put(
                    "duplicates",
                    JSONArray(duplicates.toList()),
                ).put("unexpected", JSONArray(unexpected.toList()))
                .put("runs", JSONArray(runs)).put("errors", JSONArray(errors))
                .put("jobs", jobs).put("peak_active_kernels", peak.get())
            File(directory, "result.json").writeText(report.toString(2))
            return rc == 0
        }

        private suspend fun executeCases() = coroutineScope {
            val permits = Semaphore(jobs)
            val results = expected.mapIndexed { index, name ->
                async {
                    permits.withPermit {
                        val label = "case-$index"
                        if (System.nanoTime() >= deadline) {
                            JSONObject().put("label", label).put("rc", 124)
                                .put("completed", JSONArray()).put("failed", JSONArray())
                                .put("error", "not started before deadline")
                        } else {
                            peak.accumulateAndGet(active.incrementAndGet(), ::maxOf)
                            try {
                                guest.run(
                                    spec(name),
                                    File(directory, label),
                                    deadline,
                                ).report(label)
                                    .put("cases", JSONArray(listOf(name))).also {
                                        File(
                                            directory,
                                            "$label/result.json",
                                        ).writeText(it.toString(2))
                                    }
                            } finally {
                                active.decrementAndGet()
                            }
                        }
                    }
                }
            }.awaitAll()
            for (result in results) {
                runs += result
                val ended = result.getJSONArray("completed")
                repeat(ended.length()) { completed += ended.getString(it) }
                val failures = result.getJSONArray("failed")
                repeat(failures.length()) { failed += failures.getString(it) }
                if (result.getInt("rc") != 0 || failures.length() != 0) {
                    rc = if (result.getInt("rc") == 124 || rc == 124) 124 else 1
                }
            }
        }

        private fun spec(selected: String?): JSONObject {
            val source =
                JSONObject(File(context.filesDir, "upstream-inputs/$target.json").readText())
            val args = JSONArray().put("/bin/$target")
            selected?.let { args.put("--gtest_filter=$it") }
            source.getJSONObject("process").put("args", args)
            return source
        }
    }
}

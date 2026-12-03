package com.github.rosetta.app

import android.content.Context
import java.io.File
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** Executes the host-resolved upstream shards, with one shared deadline per shard. */
internal class UpstreamTarget(
    context: Context,
    private val guest: UpstreamGuest,
    private val target: String,
    private val jobs: Int,
) {
    private val input = UpstreamInput.read(context, target)
    private val plan = input.execution
    private val policy = plan.policy
    private val directory = File(context.filesDir, "upstream-fixtures/$target").also { it.mkdirs() }
    private val active = AtomicInteger()
    private val peak = AtomicInteger()

    init {
        require(plan.target == target && jobs in 1..2)
        require(policy.budgetSource == "upstream")
        require(policy.timeoutSeconds > 0)
        require(plan.shards.size == policy.shardCount)
    }

    suspend fun run(
        execute: suspend (OciSpec, List<String>, File, Long) -> UpstreamRunReport,
    ): Boolean = coroutineScope {
        val started = System.nanoTime()
        val permits = Semaphore(jobs)
        val planned = plan.shards
        val shards = planned.map { shard ->
            async {
                permits.withPermit { Shard(shard).run(execute) }
            }
        }.awaitAll()
        val runs = shards.flatMap { it.runs }
        val expected = planned.flatMap { it.cases }
        val completed = runs.flatMap { it.completed }
        val failed = runs.flatMap { it.failed }
        val missing = expected.toSet() - completed.toSet()
        val unexpected = completed.toSet() - expected.toSet()
        val duplicates = completed.groupingBy { it }.eachCount().filterValues { it > 1 }.keys
        val errors = shards.flatMap { it.errors }
        val rc = when {
            shards.any { it.rc == 124 } -> 124

            shards.any { it.rc != 0 } ||
                listOf(missing, unexpected, duplicates, errors).any { it.isNotEmpty() } -> 1

            else -> 0
        }
        val report = TargetReport(
            target = target, rc = rc, policy = policy,
            elapsedSeconds = (System.nanoTime() - started) / 1e9,
            expected = expected, completed = completed, failed = failed,
            missing = missing.toList(), unexpected = unexpected.toList(),
            duplicates = duplicates.toList(), errors = errors, runs = runs, shards = shards,
            jobs = jobs, peakActiveKernels = peak.get(),
        )
        File(directory, "result.json").writeText(reportJson.encodeToString(report))
        rc == 0
    }

    private inner class Shard(private val shard: UpstreamInput.Shard) {
        private val started = System.nanoTime()
        private val seconds = policy.timeoutSeconds
        private val deadline = started + seconds.seconds.inWholeNanoseconds
        private val index = shard.index
        private val root = File(directory, "shard-$index").also { it.mkdirs() }
        private val expected = shard.cases
        private val runs = mutableListOf<UpstreamRunReport>()
        private val errors = mutableListOf<String>()
        private var rc = 0

        @Suppress("TooGenericExceptionCaught") // Preserve failures and remaining shard coverage.
        suspend fun run(
            execute: suspend (OciSpec, List<String>, File, Long) -> UpstreamRunReport,
        ): ShardReport {
            try {
                discover()
                executeCases(execute)
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                errors += error.stackTraceToString()
                rc = 1
            }
            if (System.nanoTime() >= deadline) rc = 124
            return report()
        }

        private suspend fun discover() {
            val listing = input.spec.copy(
                process = input.spec.process.copy(
                    args = listOf("/bin/$target", "--gtest_list_tests"),
                ),
            )
            val listed = guest.run(Json.encodeToString(listing), File(root, "list"), deadline)
            check(listed.rc == 0) { "enumeration rc=${listed.rc}: ${listed.error}" }
            check(
                UpstreamGuest.parseCases(listed.text) == plan.discovered,
            ) {
                "GTest discovery changed since the host froze shard membership"
            }
        }

        private suspend fun executeCases(
            execute: suspend (OciSpec, List<String>, File, Long) -> UpstreamRunReport,
        ) {
            val groups = if (policy.oneSandbox) {
                if (expected.isEmpty()) emptyList() else listOf(expected)
            } else {
                expected.map(::listOf)
            }
            for ((position, cases) in groups.withIndex()) {
                if (System.nanoTime() >= deadline) {
                    rc = 124
                    break
                }
                val label = "case-$position"
                val output = File(root, label).also { it.mkdirs() }
                peak.accumulateAndGet(active.incrementAndGet(), ::maxOf)
                val result = try {
                    execute(spec(cases), cases, output, deadline)
                        .copy(label = "shard-$index/$label", cases = cases)
                } finally {
                    active.decrementAndGet()
                }
                File(output, "result.json").writeText(reportJson.encodeToString(result))
                runs += result
                if (result.rc != 0 || result.failed.isNotEmpty()) {
                    rc = if (result.rc == 124 || rc == 124) 124 else 1
                }
            }
        }

        private fun report(): ShardReport {
            val completed = runs.flatMap { it.completed }
            val failed = runs.flatMap { it.failed }
            val missing = expected.toSet() - completed.toSet()
            val unexpected = completed.toSet() - expected.toSet()
            val duplicates = completed.groupingBy { it }.eachCount().filterValues { it > 1 }.keys
            if (listOf(missing, unexpected, duplicates).any { it.isNotEmpty() } && rc == 0) rc = 1
            val report = ShardReport(
                index = index, rc = rc, timeoutSeconds = seconds,
                startedMonotonicNs = started, deadlineMonotonicNs = deadline,
                elapsedSeconds = (System.nanoTime() - started) / 1e9,
                expected = expected, completed = completed, failed = failed,
                missing = missing.toList(), unexpected = unexpected.toList(),
                duplicates = duplicates.toList(), errors = errors, runs = runs,
            )
            File(root, "result.json").writeText(reportJson.encodeToString(report))
            return report
        }
    }

    private fun spec(cases: List<String>): OciSpec {
        val args = listOf("/bin/$target") +
            if (cases.isEmpty()) {
                emptyList()
            } else {
                listOf(
                    "--gtest_filter=${cases.joinToString(":")}",
                )
            }
        return input.spec.copy(process = input.spec.process.copy(args = args))
    }

    @Serializable
    private data class ShardReport(
        val index: Int,
        val rc: Int,
        @SerialName("timeout_seconds") val timeoutSeconds: Long,
        @SerialName("started_monotonic_ns") val startedMonotonicNs: Long,
        @SerialName("deadline_monotonic_ns") val deadlineMonotonicNs: Long,
        @SerialName("elapsed_seconds") val elapsedSeconds: Double,
        val expected: List<String>,
        val completed: List<String>,
        val failed: List<String>,
        val missing: List<String>,
        val unexpected: List<String>,
        val duplicates: List<String>,
        val errors: List<String>,
        val runs: List<UpstreamRunReport>,
    )

    @Serializable
    private data class TargetReport(
        val target: String,
        val rc: Int,
        val policy: UpstreamInput.Policy,
        @SerialName("elapsed_seconds") val elapsedSeconds: Double,
        val expected: List<String>,
        val completed: List<String>,
        val failed: List<String>,
        val missing: List<String>,
        val unexpected: List<String>,
        val duplicates: List<String>,
        val errors: List<String>,
        val runs: List<UpstreamRunReport>,
        val shards: List<ShardReport>,
        val jobs: Int,
        @SerialName("peak_active_kernels") val peakActiveKernels: Int,
    )

    private companion object {
        val reportJson = Json {
            encodeDefaults = true
            explicitNulls = false
        }
    }
}

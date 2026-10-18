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
import org.json.JSONArray
import org.json.JSONObject

/** Executes the host-resolved upstream shards, with one shared deadline per shard. */
internal class UpstreamTarget(
    context: Context,
    private val guest: UpstreamGuest,
    private val target: String,
    private val jobs: Int,
) {
    private val input =
        JSONObject(File(context.filesDir, "upstream-inputs/$target.json").readText())
    private val plan = input.getJSONObject("execution")
    private val policy = plan.getJSONObject("policy")
    private val directory = File(context.filesDir, "upstream-fixtures/$target").also { it.mkdirs() }
    private val active = AtomicInteger()
    private val peak = AtomicInteger()

    init {
        require(plan.getString("target") == target && jobs in 1..2)
        require(policy.getString("budget_source") == "upstream")
        require(policy.getLong("timeout_seconds") > 0)
        require(plan.getJSONArray("shards").length() == policy.getInt("shard_count"))
    }

    suspend fun run(
        execute: suspend (JSONObject, List<String>, File, Long) -> JSONObject,
    ): Boolean = coroutineScope {
        val started = System.nanoTime()
        val permits = Semaphore(jobs)
        val planned = plan.getJSONArray("shards")
        val shards = (0 until planned.length()).map { index ->
            async {
                permits.withPermit { Shard(planned.getJSONObject(index)).run(execute) }
            }
        }.awaitAll()
        val runs = shards.flatMap { objects(it.getJSONArray("runs")) }
        val expected = (0 until planned.length()).flatMap {
            strings(planned.getJSONObject(it).getJSONArray("cases"))
        }
        val completed = runs.flatMap { strings(it.getJSONArray("completed")) }
        val failed = runs.flatMap { strings(it.getJSONArray("failed")) }
        val missing = expected.toSet() - completed.toSet()
        val unexpected = completed.toSet() - expected.toSet()
        val duplicates = completed.groupingBy { it }.eachCount().filterValues { it > 1 }.keys
        val errors = shards.flatMap { strings(it.getJSONArray("errors")) }
        val rc = when {
            shards.any { it.getInt("rc") == 124 } -> 124

            shards.any { it.getInt("rc") != 0 } ||
                listOf(missing, unexpected, duplicates, errors).any { it.isNotEmpty() } -> 1

            else -> 0
        }
        val report = JSONObject().put("target", target).put("rc", rc).put("policy", policy)
            .put("elapsed_seconds", (System.nanoTime() - started) / 1e9)
            .put("expected", JSONArray(expected)).put("completed", JSONArray(completed))
            .put("failed", JSONArray(failed)).put("missing", JSONArray(missing.toList()))
            .put("unexpected", JSONArray(unexpected.toList()))
            .put("duplicates", JSONArray(duplicates.toList())).put("errors", JSONArray(errors))
            .put("runs", JSONArray(runs)).put("shards", JSONArray(shards))
            .put("jobs", jobs).put("peak_active_kernels", peak.get())
        File(directory, "result.json").writeText(report.toString(2))
        rc == 0
    }

    private inner class Shard(private val shard: JSONObject) {
        private val started = System.nanoTime()
        private val seconds = policy.getLong("timeout_seconds")
        private val deadline = started + seconds.seconds.inWholeNanoseconds
        private val index = shard.getInt("index")
        private val root = File(directory, "shard-$index").also { it.mkdirs() }
        private val expected = strings(shard.getJSONArray("cases"))
        private val runs = mutableListOf<JSONObject>()
        private val errors = mutableListOf<String>()
        private var rc = 0

        @Suppress("TooGenericExceptionCaught") // Preserve failures and remaining shard coverage.
        suspend fun run(
            execute: suspend (JSONObject, List<String>, File, Long) -> JSONObject,
        ): JSONObject {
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
            val listing = spec(emptyList()).apply {
                getJSONObject("process").getJSONArray("args").put("--gtest_list_tests")
            }
            val listed = guest.run(listing, File(root, "list"), deadline)
            check(listed.rc == 0) { "enumeration rc=${listed.rc}: ${listed.error}" }
            check(
                UpstreamGuest.parseCases(listed.text) == strings(plan.getJSONArray("discovered")),
            ) {
                "GTest discovery changed since the host froze shard membership"
            }
        }

        private suspend fun executeCases(
            execute: suspend (JSONObject, List<String>, File, Long) -> JSONObject,
        ) {
            val groups = if (policy.getBoolean("one_sandbox")) {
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
                } finally {
                    active.decrementAndGet()
                }
                result.put("label", "shard-$index/$label").put("cases", JSONArray(cases))
                File(output, "result.json").writeText(result.toString(2))
                runs += result
                if (result.getInt("rc") != 0 || result.getJSONArray("failed").length() != 0) {
                    rc = if (result.getInt("rc") == 124 || rc == 124) 124 else 1
                }
            }
        }

        private fun report(): JSONObject {
            val completed = runs.flatMap { strings(it.getJSONArray("completed")) }
            val failed = runs.flatMap { strings(it.getJSONArray("failed")) }
            val missing = expected.toSet() - completed.toSet()
            val unexpected = completed.toSet() - expected.toSet()
            val duplicates = completed.groupingBy { it }.eachCount().filterValues { it > 1 }.keys
            if (listOf(missing, unexpected, duplicates).any { it.isNotEmpty() } && rc == 0) rc = 1
            val report = JSONObject().put("index", index).put("rc", rc)
                .put("timeout_seconds", seconds).put("started_monotonic_ns", started)
                .put("deadline_monotonic_ns", deadline)
                .put("elapsed_seconds", (System.nanoTime() - started) / 1e9)
                .put("expected", JSONArray(expected)).put("completed", JSONArray(completed))
                .put("failed", JSONArray(failed)).put("missing", JSONArray(missing.toList()))
                .put("unexpected", JSONArray(unexpected.toList()))
                .put("duplicates", JSONArray(duplicates.toList())).put("errors", JSONArray(errors))
                .put("runs", JSONArray(runs))
            File(root, "result.json").writeText(report.toString(2))
            return report
        }
    }

    private fun spec(cases: List<String>): JSONObject {
        val source = JSONObject(input.getJSONObject("spec").toString())
        val args = JSONArray().put("/bin/$target")
        if (cases.isNotEmpty()) args.put("--gtest_filter=${cases.joinToString(":")}")
        source.getJSONObject("process").put("args", args)
        return source
    }

    private fun strings(array: JSONArray): List<String> =
        (0 until array.length()).map(array::getString)

    private fun objects(array: JSONArray): List<JSONObject> =
        (0 until array.length()).map(array::getJSONObject)
}

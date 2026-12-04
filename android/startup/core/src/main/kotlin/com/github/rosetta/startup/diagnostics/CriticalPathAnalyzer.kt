package com.github.rosetta.startup.diagnostics

import com.github.rosetta.startup.StartupStats
import com.github.rosetta.startup.TaskRecord
import com.github.rosetta.startup.TaskStatus

/** Computes the critical path (longest self-time dependency chain) of a [StartupStats] snapshot. */
object CriticalPathAnalyzer {
    fun analyze(stats: StartupStats): List<TaskRecord> {
        val executed = stats.tasks.filter { it.status != TaskStatus.CACHED }
        if (executed.isEmpty()) return emptyList()

        val byName = executed.associateBy { it.name }
        val memoDuration = HashMap<String, Long>(executed.size)
        val memoPrev = HashMap<String, String?>(executed.size)
        val visiting = HashSet<String>()

        fun longestEndingAt(name: String): Long {
            memoDuration[name]?.let { return it }
            val record = byName[name] ?: return 0L
            if (!visiting.add(name)) return record.selfDuration.inWholeNanoseconds

            var bestDep: String? = null
            var bestDepDuration = -1L
            for (dep in record.dependencies) {
                if (dep in byName) {
                    val depTotal = longestEndingAt(dep)
                    if (depTotal > bestDepDuration) {
                        bestDepDuration = depTotal
                        bestDep = dep
                    }
                }
            }

            visiting.remove(name)
            val total = record.selfDuration.inWholeNanoseconds + bestDepDuration.coerceAtLeast(0L)
            memoDuration[name] = total
            memoPrev[name] = bestDep
            return total
        }

        var endTask: String? = null
        var maxDuration = -1L
        for (record in executed) {
            val total = longestEndingAt(record.name)
            if (total > maxDuration) {
                maxDuration = total
                endTask = record.name
            }
        }

        val chain = ArrayList<TaskRecord>()
        var cursor = endTask
        val seen = HashSet<String>()
        while (cursor != null && seen.add(cursor)) {
            val rec = byName[cursor] ?: break
            chain.add(rec)
            cursor = memoPrev[cursor]
        }
        chain.reverse()
        return chain
    }
}

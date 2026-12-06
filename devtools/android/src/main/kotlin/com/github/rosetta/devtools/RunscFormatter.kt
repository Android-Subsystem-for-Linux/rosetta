package com.github.rosetta.devtools

import com.github.rosetta.proto.hosted.ContainerStats
import com.github.rosetta.proto.hosted.Features
import com.github.rosetta.proto.hosted.MemoryUsage
import com.github.rosetta.proto.hosted.ProcessInfo
import com.github.rosetta.proto.hosted.SyscallCompatibility
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.addJsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

/** Pure tabular and JSON formatters for `runsc` CLI inspection commands. */
internal object RunscFormatter {
    private const val TABLE_COLUMN_WIDTH = 10
    private const val TABLE_COLUMN_PADDING = 3

    fun processTable(processes: List<ProcessInfo>): String {
        val rows =
            listOf(listOf("UID", "PID", "PPID", "PGID", "C", "TTY", "STIME", "TIME", "CMD")) +
                processes.map {
                    listOf(
                        it.uid.toUInt().toString(), it.pid.toString(), it.ppid.toString(),
                        it.pgid.toString(), it.c.toString(), it.tty, it.stime, it.time, it.cmd,
                    )
                }
        return formatTable(rows)
    }

    fun syscallTable(table: SyscallCompatibility): String {
        val rows = buildList {
            add(listOf("NUM", "NAME", "SUPPORT", "NOTE"))
            for (entry in table.entriesList) {
                add(listOf(entry.number.toString(), entry.name, entry.support, entry.note))
                entry.urlsList.forEach { add(listOf("", "", "", "See: $it")) }
            }
        }
        return "${table.os}/${table.arch}:\n\n${formatTable(rows)}"
    }

    fun syscallCsv(table: SyscallCompatibility): String {
        val rows = buildList {
            add(listOf("OS", "Arch", "Num", "Name", "Support", "Note"))
            for (entry in table.entriesList) {
                val note = buildString {
                    append(entry.note)
                    entry.urlsList.forEach { append("\nSee: $it") }
                }
                add(
                    listOf(
                        table.os,
                        table.arch,
                        entry.number.toString(),
                        entry.name,
                        entry.support,
                        note,
                    ),
                )
            }
        }
        return rows.joinToString("\n") { row ->
            row.joinToString(",") { "\"${it.replace("\"", "\"\"")}\"" }
        }
    }

    fun syscallJson(table: SyscallCompatibility): JsonObject = buildJsonObject {
        putJsonObject(table.os) {
            putJsonObject(table.arch) {
                putJsonObject("syscalls") {
                    for (entry in table.entriesList) {
                        putJsonObject(entry.number.toString()) {
                            put("name", entry.name)
                            put("support", entry.support)
                            if (entry.note.isNotEmpty()) put("note", entry.note)
                            if (entry.urlsCount > 0) {
                                put("urls", JsonArray(entry.urlsList.map(::JsonPrimitive)))
                            }
                        }
                    }
                }
            }
        }
    }

    fun memoryUsageJson(usage: MemoryUsage): JsonObject = buildJsonObject {
        put("Unknown", usage.unknown)
        put("System", usage.system)
        put("Anonymous", usage.anonymous)
        put("PageCache", usage.pageCache)
        put("Mapped", usage.mapped)
        put("Tmpfs", usage.tmpfs)
        put("Ramdiskfs", usage.ramdiskfs)
        put("Total", usage.total)
    }

    fun featuresJson(features: Features): JsonObject = buildJsonObject {
        put("ociVersionMin", features.ociVersionMin)
        put("ociVersionMax", features.ociVersionMax)
        put("mountOptions", JsonArray(features.mountOptionsList.map(::JsonPrimitive)))
        putJsonObject("linux") {
            put("namespaces", JsonArray(features.linuxNamespacesList.map(::JsonPrimitive)))
        }
    }

    fun statsJson(id: String, stats: ContainerStats): JsonObject = buildJsonObject {
        put("type", "stats")
        put("id", id)
        putJsonObject("data") {
            putJsonObject("cpu") {
                putJsonObject("usage") { put("total", stats.cpuUsageNanos) }
            }
            putJsonObject("memory") {
                putJsonObject("usage") { put("usage", stats.memoryUsageBytes) }
            }
            putJsonObject("pids") { put("current", stats.pidsCurrent) }
            putJsonArray("network_interfaces") {
                for (nic in stats.networkInterfacesList) {
                    addJsonObject {
                        put("Name", nic.name)
                        put("RxBytes", nic.rxBytes)
                        put("RxPackets", nic.rxPackets)
                        put("TxBytes", nic.txBytes)
                        put("TxPackets", nic.txPackets)
                    }
                }
            }
        }
    }

    private fun formatTable(rows: List<List<String>>): String {
        val widths = rows.first().indices.map { column ->
            maxOf(TABLE_COLUMN_WIDTH, rows.maxOf { it[column].length } + TABLE_COLUMN_PADDING)
        }
        return rows.joinToString("\n") { row ->
            row.mapIndexed { column, cell ->
                if (column == row.lastIndex) cell else cell.padEnd(widths[column])
            }.joinToString("")
        }
    }
}

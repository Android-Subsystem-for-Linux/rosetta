package com.github.asl.devtools

import com.github.asl.proto.hosted.ContainerStats
import com.github.asl.proto.hosted.Features
import com.github.asl.proto.hosted.MemoryUsage
import com.github.asl.proto.hosted.NetworkInterfaceStats
import com.github.asl.proto.hosted.ProcessInfo
import com.github.asl.proto.hosted.SyscallCompatibility
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RunscFormatterTest {
    @Test
    fun processTableFormatsHeaderAndRows() {
        val output = RunscFormatter.processTable(
            listOf(
                ProcessInfo.newBuilder()
                    .setUid(0)
                    .setPid(1)
                    .setPpid(0)
                    .setPgid(1)
                    .setC(0)
                    .setTty("?")
                    .setStime("10:00")
                    .setTime("00:00:01")
                    .setCmd("/bin/sh")
                    .build(),
            ),
        )
        val lines = output.lines()
        assertEquals(2, lines.size)
        assertTrue(lines[0].startsWith("UID"))
        assertTrue(lines[0].endsWith("CMD"))
        assertTrue(lines[1].endsWith("/bin/sh"))
    }

    @Test
    fun syscallTableCsvAndJsonPreserveNotesAndUrls() {
        val table = SyscallCompatibility.newBuilder()
            .setOs("linux")
            .setArch("arm64")
            .addEntries(
                SyscallCompatibility.Entry.newBuilder()
                    .setNumber(1)
                    .setName("write")
                    .setSupport("full")
                    .setNote("has \"quotes\"")
                    .addUrls("https://example.invalid/doc"),
            )
            .addEntries(
                SyscallCompatibility.Entry.newBuilder()
                    .setNumber(2)
                    .setName("open")
                    .setSupport("partial"),
            )
            .build()

        val text = RunscFormatter.syscallTable(table)
        assertTrue(text.startsWith("linux/arm64:\n\n"))
        assertTrue(text.contains("See: https://example.invalid/doc"))

        val csv = RunscFormatter.syscallCsv(table)
        assertTrue(csv.startsWith("\"OS\",\"Arch\",\"Num\",\"Name\",\"Support\",\"Note\"\n"))
        assertTrue(csv.contains("\"has \"\"quotes\"\"\nSee: https://example.invalid/doc\""))

        val json = RunscFormatter.syscallJson(table)
        val syscalls = json["linux"]!!.jsonObject["arm64"]!!.jsonObject["syscalls"]!!.jsonObject
        val entry1 = syscalls["1"]!!.jsonObject
        assertEquals("write", entry1["name"]!!.jsonPrimitive.content)
        assertEquals("has \"quotes\"", entry1["note"]!!.jsonPrimitive.content)
        assertEquals(
            "https://example.invalid/doc",
            entry1["urls"]!!.jsonArray[0].jsonPrimitive.content,
        )
        val entry2 = syscalls["2"]!!.jsonObject
        assertFalse("note" in entry2)
        assertFalse("urls" in entry2)
    }

    @Test
    fun memoryUsageFeaturesAndStatsJsonMatchSchema() {
        val mem = RunscFormatter.memoryUsageJson(
            MemoryUsage.newBuilder()
                .setUnknown(1)
                .setSystem(2)
                .setAnonymous(3)
                .setPageCache(4)
                .setMapped(5)
                .setTmpfs(6)
                .setRamdiskfs(7)
                .setTotal(28)
                .build(),
        )
        assertEquals(28L, mem["Total"]!!.jsonPrimitive.long)
        assertEquals(4L, mem["PageCache"]!!.jsonPrimitive.long)

        val features = RunscFormatter.featuresJson(
            Features.newBuilder()
                .setOciVersionMin("1.0.0")
                .setOciVersionMax("1.0.2")
                .addAllMountOptions(listOf("ro", "rw"))
                .addAllLinuxNamespaces(listOf("pid", "network"))
                .build(),
        )
        assertEquals("1.0.0", features["ociVersionMin"]!!.jsonPrimitive.content)
        assertEquals("1.0.2", features["ociVersionMax"]!!.jsonPrimitive.content)
        assertEquals(
            listOf("ro", "rw"),
            features["mountOptions"]!!.jsonArray.map { it.jsonPrimitive.content },
        )
        assertEquals(
            listOf("pid", "network"),
            features["linux"]!!.jsonObject["namespaces"]!!.jsonArray.map {
                it.jsonPrimitive.content
            },
        )

        val stats = RunscFormatter.statsJson(
            "ctr-1",
            ContainerStats.newBuilder()
                .setCpuUsageNanos(1234)
                .setMemoryUsageBytes(5678)
                .setPidsCurrent(9)
                .addNetworkInterfaces(
                    NetworkInterfaceStats.newBuilder()
                        .setName("eth0")
                        .setRxBytes(10)
                        .setRxPackets(2)
                        .setTxBytes(20)
                        .setTxPackets(3),
                )
                .build(),
        )
        assertEquals("stats", stats["type"]!!.jsonPrimitive.content)
        assertEquals("ctr-1", stats["id"]!!.jsonPrimitive.content)
        val data = stats["data"]!!.jsonObject
        assertEquals(9, data["pids"]!!.jsonObject["current"]!!.jsonPrimitive.int)
        assertEquals(
            "eth0",
            data["network_interfaces"]!!.jsonArray[0].jsonObject["Name"]!!.jsonPrimitive.content,
        )
    }
}

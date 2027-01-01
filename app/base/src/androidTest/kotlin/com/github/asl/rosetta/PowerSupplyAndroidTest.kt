package com.github.asl.rosetta

import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import android.os.ParcelFileDescriptor
import androidx.core.content.ContextCompat
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlin.math.abs
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Verifies Android BatteryManager -> Sentry /sys/class/power_supply and checkpoint/restore. */
class PowerSupplyAndroidTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test
    fun guestReadsHostPowerSupplyNodesAndUdevMetadata() = runBlocking(Dispatchers.IO) {
        val sticky = checkNotNull(
            ContextCompat.registerReceiver(
                context,
                null,
                IntentFilter(Intent.ACTION_BATTERY_CHANGED),
                ContextCompat.RECEIVER_NOT_EXPORTED,
            ),
        ) { "Host device did not provide sticky ACTION_BATTERY_CHANGED intent" }
        val hostOnline = sticky.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) != 0
        val hostPresent = sticky.getBooleanExtra(BatteryManager.EXTRA_PRESENT, false)
        val hostLevel = sticky.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val hostScale = sticky.getIntExtra(BatteryManager.EXTRA_SCALE, -1)

        val workDir = directory("inspect")
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val script = """
                    set -e
                    echo "AC_TYPE=$(cat /sys/class/power_supply/AC/type)"
                    echo "AC_SCOPE=$(cat /sys/class/power_supply/AC/scope)"
                    echo "AC_ONLINE=$(cat /sys/class/power_supply/AC/online)"
                    echo "AC_LINK=$(readlink /sys/class/power_supply/AC)"
                    echo "AC_SUBSYS=$(readlink /sys/class/power_supply/AC/subsystem)"
                    grep -q '^DEVTYPE=power_supply$' /sys/class/power_supply/AC/uevent
                    grep -q '^POWER_SUPPLY_NAME=AC$' /sys/class/power_supply/AC/uevent
                    grep -q '^I:' /run/udev/data/+power_supply:AC
                    grep -q '^E:POWER_SUPPLY_NAME=AC$' /run/udev/data/+power_supply:AC
                    if [ -d /sys/class/power_supply/BAT0 ]; then
                        echo "BAT_EXISTS=1"
                        echo "BAT_TYPE=$(cat /sys/class/power_supply/BAT0/type)"
                        echo "BAT_SCOPE=$(cat /sys/class/power_supply/BAT0/scope)"
                        echo "BAT_PRESENT=$(cat /sys/class/power_supply/BAT0/present)"
                        echo "BAT_STATUS=$(cat /sys/class/power_supply/BAT0/status)"
                        echo "BAT_HEALTH=$(cat /sys/class/power_supply/BAT0/health)"
                        if [ -f /sys/class/power_supply/BAT0/capacity ]; then
                            echo "BAT_CAP=$(cat /sys/class/power_supply/BAT0/capacity)"
                            echo "BAT_CAP_LEVEL=$(cat /sys/class/power_supply/BAT0/capacity_level)"
                        fi
                        grep -q '^DEVTYPE=power_supply$' /sys/class/power_supply/BAT0/uevent
                        grep -q '^POWER_SUPPLY_NAME=BAT0$' /sys/class/power_supply/BAT0/uevent
                        grep -q '^POWER_SUPPLY_TYPE=Battery$' /sys/class/power_supply/BAT0/uevent
                        grep -q '^I:' /run/udev/data/+power_supply:BAT0
                        grep -q '^E:POWER_SUPPLY_NAME=BAT0$' /run/udev/data/+power_supply:BAT0
                    else
                        echo "BAT_EXISTS=0"
                    fi
                """.trimIndent()
                val result = guest.run(spec(script), workDir, deadline())
                assertEquals("Guest output:\n${result.text}", 0, result.rc)
                assertNull(result.error)

                val kv = parseKeyValues(workDir)
                assertEquals("Mains", kv["AC_TYPE"])
                assertEquals("System", kv["AC_SCOPE"])
                assertEquals(if (hostOnline) "1" else "0", kv["AC_ONLINE"])
                assertEquals("../../devices/virtual/power_supply/AC", kv["AC_LINK"])
                assertEquals("../../../../class/power_supply", kv["AC_SUBSYS"])

                if (hostPresent) {
                    assertEquals("1", kv["BAT_EXISTS"])
                    assertEquals("Battery", kv["BAT_TYPE"])
                    assertEquals("System", kv["BAT_SCOPE"])
                    assertEquals("1", kv["BAT_PRESENT"])
                    assertTrue(
                        "Unexpected BAT0 status: ${kv["BAT_STATUS"]}",
                        kv["BAT_STATUS"] in VALID_STATUSES,
                    )
                    assertTrue(
                        "Unexpected BAT0 health: ${kv["BAT_HEALTH"]}",
                        kv["BAT_HEALTH"] in VALID_HEALTHS,
                    )
                    if (hostLevel >= 0 && hostScale > 0) {
                        val expectedPct =
                            ((hostLevel.toLong() * 100L + hostScale.toLong() / 2L) / hostScale)
                                .toInt()
                        val guestPct = checkNotNull(kv["BAT_CAP"]?.toIntOrNull()) {
                            "Missing numeric BAT0 capacity in $kv"
                        }
                        assertTrue(
                            "Expected guest capacity ($guestPct) near host ($expectedPct)",
                            abs(guestPct - expectedPct) <= 5,
                        )
                        assertTrue(
                            "Unexpected BAT0 capacity_level: ${kv["BAT_CAP_LEVEL"]}",
                            kv["BAT_CAP_LEVEL"] in VALID_CAPACITY_LEVELS,
                        )
                    }
                } else {
                    assertEquals("0", kv["BAT_EXISTS"])
                }
            }
        } finally {
            workDir.deleteRecursively()
        }
    }

    @Test
    fun powerSupplySurvivesCheckpointRestore() = runBlocking(Dispatchers.IO) {
        val saved = directory("saved")
        val restored = directory("restored")
        val image = directory("image")
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val script = """
                    set -e
                    exec 3</sys/class/power_supply/AC/online
                    HAD_BAT=0
                    if [ -d /sys/class/power_supply/BAT0 ]; then
                        HAD_BAT=1
                        PRE_CAP=$(cat /sys/class/power_supply/BAT0/capacity)
                        test -n "${'$'}PRE_CAP"
                    fi
                    i=0
                    while [ ${'$'}i -lt 50 ]; do
                        echo "TICK_${'$'}i"
                        i=${'$'}((i + 1))
                        sleep 0.1
                    done
                    echo "FD_ONLINE=$(cat <&3)"
                    exec 3<&-
                    echo "AFTER_ONLINE=$(cat /sys/class/power_supply/AC/online)"
                    echo "HAD_BAT=${'$'}HAD_BAT"
                    grep -q '^I:' /run/udev/data/+power_supply:AC
                    if [ "${'$'}HAD_BAT" -eq 1 ]; then
                        test -d /sys/class/power_supply/BAT0
                        echo "AFTER_CAP=$(cat /sys/class/power_supply/BAT0/capacity)"
                        grep -q '^DEVTYPE=power_supply$' /sys/class/power_supply/BAT0/uevent
                        grep -q '^I:' /run/udev/data/+power_supply:BAT0
                    fi
                    echo "DONE"
                """.trimIndent()
                val containerSpec = spec(script)
                val first = guest.run(
                    containerSpec,
                    saved,
                    deadline(),
                    onStarted = { container ->
                        awaitLine(File(saved, "stdout.log"), "TICK_1")
                        container.checkpoint(image.absolutePath, false)
                    },
                )
                assertEquals("Checkpoint run failed:\n${first.text}", 0, first.rc)
                assertNull(first.error)
                assertTrue(File(image, "checkpoint.img").isFile)

                val second = guest.run(
                    containerSpec,
                    restored,
                    deadline(),
                    launch = restoreFrom(image),
                )
                assertEquals("Restored run failed:\n${second.text}", 0, second.rc)
                assertNull(second.error)

                val kv = parseKeyValues(restored)
                assertTrue(
                    "Expected FD_ONLINE 0 or 1, got $kv",
                    kv["FD_ONLINE"] == "0" || kv["FD_ONLINE"] == "1",
                )
                assertTrue(
                    "Expected AFTER_ONLINE 0 or 1, got $kv",
                    kv["AFTER_ONLINE"] == "0" || kv["AFTER_ONLINE"] == "1",
                )
                if (kv["HAD_BAT"] == "1") {
                    val parsed = kv["AFTER_CAP"]?.toIntOrNull()
                    assertTrue(
                        "Expected capacity in 0..100, got ${kv["AFTER_CAP"]}",
                        parsed in 0..100,
                    )
                }
                assertTrue(
                    "Expected DONE marker in restored output",
                    "DONE" in File(restored, "stdout.log").readLines().map(String::trim),
                )
            }
        } finally {
            listOf(saved, restored, image).forEach { it.deleteRecursively() }
        }
    }

    private fun restoreFrom(
        image: File,
    ): suspend (GuestContainer, Array<ParcelFileDescriptor>) -> Unit = { container, stdio ->
        container.restore(image.absolutePath, Array(stdio.size) { stdio[it] })
    }

    private suspend fun awaitLine(file: File, line: String) {
        TestFixtures.awaitCondition { file.exists() && line in file.readLines() }
    }

    private fun parseKeyValues(directory: File): Map<String, String> = File(directory, "stdout.log")
        .readLines()
        .mapNotNull { line ->
            val idx = line.indexOf('=')
            if (idx <= 0) null else line.substring(0, idx) to line.substring(idx + 1).trim()
        }
        .toMap()

    private fun deadline() = System.nanoTime() + 60.seconds.inWholeNanoseconds

    private fun directory(suffix: String): File =
        TestFixtures.tempDir(context.filesDir, "power-supply-$suffix")

    private fun spec(script: String): String = TestFixtures.runscShellSpec(context, script)

    private companion object {
        val VALID_STATUSES = setOf("Charging", "Discharging", "Not charging", "Full", "Unknown")
        val VALID_HEALTHS = setOf(
            "Good",
            "Overheat",
            "Dead",
            "Over voltage",
            "Unspecified failure",
            "Cold",
            "Unknown",
        )
        val VALID_CAPACITY_LEVELS = setOf("Full", "High", "Normal", "Low", "Critical")
    }
}

package com.github.asl.rosetta.baselineprofile

import androidx.benchmark.macro.BaselineProfileMode
import androidx.benchmark.macro.CompilationMode
import androidx.benchmark.macro.StartupMode
import androidx.benchmark.macro.StartupTimingMetric
import androidx.benchmark.macro.junit4.MacrobenchmarkRule
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.filters.LargeTest
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.Until
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Cold-start macrobenchmarks measuring TTID and TTFD (`MainShellActivity.reportFullyDrawn`) without
 * pre-compilation versus with the shipped Baseline Profile.
 *
 * Run on a physical arm64 device with:
 * `bazel build //app:rosetta_release //app/benchmark:benchmark_apk` (install both APKs, then run
 * `adb shell am instrument -w -e class com.github.asl.rosetta.baselineprofile.StartupBenchmarks com.github.asl.rosetta.baselineprofile/androidx.test.runner.AndroidJUnitRunner`)
 */
@RunWith(AndroidJUnit4::class)
@LargeTest
class StartupBenchmarks {
    @get:Rule
    val rule = MacrobenchmarkRule()

    @Test
    fun startupCompilationNone() = benchmark(CompilationMode.None())

    @Test
    fun startupCompilationBaselineProfiles() =
        benchmark(CompilationMode.Partial(BaselineProfileMode.Require))

    private fun benchmark(compilationMode: CompilationMode) {
        val packageName = InstrumentationRegistry.getArguments()
            .getString("targetAppId")
            ?.takeIf { it.isNotBlank() }
            ?: DEFAULT_PACKAGE_NAME

        rule.measureRepeated(
            packageName = packageName,
            metrics = listOf(StartupTimingMetric()),
            compilationMode = compilationMode,
            startupMode = StartupMode.COLD,
            iterations = 5,
            setupBlock = { pressHome() },
        ) {
            startActivityAndWait()
            device.wait(Until.gone(By.res(LAUNCH_OVERLAY_TAG)), LAUNCH_TIMEOUT_MS)
            device.waitForIdle()
        }
    }

    private companion object {
        const val DEFAULT_PACKAGE_NAME = "com.github.asl.rosetta"
        const val LAUNCH_OVERLAY_TAG = "rosetta_dashboard_overlay"
        const val LAUNCH_TIMEOUT_MS = 120_000L
    }
}

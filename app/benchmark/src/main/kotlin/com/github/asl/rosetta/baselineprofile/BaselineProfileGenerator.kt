package com.github.asl.rosetta.baselineprofile

import androidx.benchmark.macro.junit4.BaselineProfileRule
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.filters.LargeTest
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.Until
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Generates Baseline Profile (`baseline-prof.txt`) and Startup Profile (`startup-prof.txt`) rules
 * covering Rosetta's cold launch path across the main UI process, `:supervisor`, and container
 * employee bootstrap through first dashboard hand-off.
 *
 * Run on a connected arm64 device (API 33+) or userdebug emulator (API 29+) with:
 * `bazel run --config=local //tests/device -- baseline-profile --serial <serial>`
 */
@RunWith(AndroidJUnit4::class)
@LargeTest
class BaselineProfileGenerator {
    @get:Rule
    val rule = BaselineProfileRule()

    @Test
    fun generate() {
        val packageName = InstrumentationRegistry.getArguments()
            .getString("targetAppId")
            ?.takeIf { it.isNotBlank() }
            ?: DEFAULT_PACKAGE_NAME

        rule.collect(
            packageName = packageName,
            maxIterations = 8,
            stableIterations = 2,
            includeInStartupProfile = true,
        ) {
            pressHome()
            startActivityAndWait()
            // Wait until DashboardLaunchScreen hands over to the rendered Arcane dashboard so
            // StartupEngine DAG, Compose splash/skeleton, WebView, and :supervisor startup are
            // all exercised within the recorded profile.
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

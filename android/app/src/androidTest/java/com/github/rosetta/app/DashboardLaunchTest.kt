package com.github.rosetta.app

import android.app.Instrumentation
import android.app.UiAutomation
import android.content.Intent
import android.graphics.Rect
import android.os.Build
import android.os.Process
import android.os.SystemClock
import android.view.InputDevice
import android.view.MotionEvent
import android.view.accessibility.AccessibilityNodeInfo
import androidx.core.view.allViews
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertNotSame
import org.junit.Test
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoView

class DashboardLaunchTest {
    @Test
    fun killedPageRestoresWhereItWas() = runBlocking {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        // A connected UiAutomation enables accessibility, so Gecko exposes the page's nodes.
        val automation = instrumentation.uiAutomation
        val activity = start(instrumentation)
        try {
            awaitAccessibility { findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null }
            val first = withContext(Dispatchers.Main) { session(activity) }
            killContentProcesses()
            awaitUi { session(activity) !== first }
            // The restored page keeps its route, so the container card is still there to tap.
            tap(automation, "rosetta-ui")
            awaitUi { activity.onBackPressedDispatcher.hasEnabledCallbacks() }
            check(findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null)
        } finally {
            withContext(Dispatchers.Main) { activity.finish() }
        }
    }

    @Test
    fun pageThatDiesWhileRestoringShowsTheErrorCard() = runBlocking {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val automation = instrumentation.uiAutomation
        val activity = start(instrumentation)
        try {
            awaitAccessibility { findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null }
            val first = withContext(Dispatchers.Main) { session(activity) }
            killContentProcesses()
            awaitUi { session(activity) !== first }
            withContext(Dispatchers.Main) { session(activity).loadUri("about:crashcontent") }
            awaitAccessibility {
                findByTag(automation, DashboardStatusCapsule.TAG_RETRY_BUTTON) != null
            }
            val details = checkNotNull(
                findByTag(automation, DashboardStatusCapsule.TAG_FAILURE_DETAILS),
            )
            check(!details.text.isNullOrEmpty())
            val retry = checkNotNull(
                findByTag(automation, DashboardStatusCapsule.TAG_RETRY_BUTTON),
            )
            check(retry.performAction(AccessibilityNodeInfo.ACTION_CLICK))
            awaitAccessibility { findByTag(automation, DashboardLaunchScreen.TAG_OVERLAY) == null }
            withContext(Dispatchers.Main) {
                assertNotSame(first, session(activity))
                check(!activity.onBackPressedDispatcher.hasEnabledCallbacks())
            }
            tap(automation, "rosetta-ui")
            // The container page is a history entry above the list, so back now stays in the page.
            awaitUi { activity.onBackPressedDispatcher.hasEnabledCallbacks() }
        } finally {
            withContext(Dispatchers.Main) { activity.finish() }
        }
    }

    private fun start(instrumentation: Instrumentation): MainActivity =
        instrumentation.startActivitySync(
            Intent(instrumentation.targetContext, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        ) as MainActivity

    private fun session(activity: MainActivity): GeckoSession = checkNotNull(
        activity.window.decorView.allViews.filterIsInstance<GeckoView>().single().session,
    )

    /** Kills the Gecko content processes, as the system does when it reclaims them. */
    private fun killContentProcesses() {
        val pids = File("/proc").listFiles().orEmpty()
            .filter { it.name.all(Char::isDigit) }
            // Gecko names them "<package>:tab<N>" or "<package>:sandboxed_tab_<...>".
            .filter { pid -> commandLine(pid).contains("tab") }
            .map { it.name.toInt() }
        check(pids.isNotEmpty()) { "No Gecko content process to kill" }
        pids.forEach { Process.killProcess(it) }
    }

    /** The process entry can disappear between listing it and reading it. */
    private fun commandLine(pid: File): String =
        runCatching { File(pid, "cmdline").readText() }.getOrDefault("")

    /** Touches the middle of the first page node labelled [label], as a finger would. */
    private suspend fun tap(automation: UiAutomation, label: String) {
        val bounds = Rect()
        withTimeout(60.seconds) {
            while (true) {
                val node = automation.rootInActiveWindow?.let { find(it, label) }
                if (node != null) {
                    node.getBoundsInScreen(bounds)
                    break
                }
                delay(200)
            }
        }
        val down = SystemClock.uptimeMillis()
        for (action in listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP)) {
            val event = MotionEvent.obtain(
                down,
                SystemClock.uptimeMillis(),
                action,
                bounds.exactCenterX(),
                bounds.exactCenterY(),
                0,
            )
            event.source = InputDevice.SOURCE_TOUCHSCREEN
            InstrumentationRegistry.getInstrumentation().sendPointerSync(event)
            event.recycle()
        }
    }

    /**
     * Queries the live Compose accessibility tree off the main thread. Android's in-process
     * `AccessibilityCache` can retain removed Compose virtual nodes across polling ticks, so flush
     * it on API 34+ and verify any match via [AccessibilityNodeInfo.refresh] on older releases.
     */
    private fun findByTag(automation: UiAutomation, tag: String): AccessibilityNodeInfo? {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            automation.clearCache()
        }
        return automation.rootInActiveWindow?.let { searchByTag(it, tag) }
            ?.takeIf { it.refresh() }
    }

    private fun searchByTag(node: AccessibilityNodeInfo, tag: String): AccessibilityNodeInfo? {
        if (node.viewIdResourceName == tag) return node
        for (i in 0 until node.childCount) {
            node.getChild(i)?.let { searchByTag(it, tag) }?.let { return it }
        }
        return null
    }

    private fun find(node: AccessibilityNodeInfo, label: String): AccessibilityNodeInfo? {
        if (node.text?.toString() == label || node.contentDescription?.toString() == label) {
            return node
        }
        for (i in 0 until node.childCount) {
            node.getChild(i)?.let { find(it, label) }?.let { return it }
        }
        return null
    }

    private suspend fun awaitAccessibility(condition: () -> Boolean) = withTimeout(180.seconds) {
        while (!condition()) delay(50)
    }

    private suspend fun awaitUi(visible: () -> Boolean) = withTimeout(180.seconds) {
        while (!withContext(Dispatchers.Main) { visible() }) delay(50)
    }
}

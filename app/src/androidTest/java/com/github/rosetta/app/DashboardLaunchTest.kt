package com.github.rosetta.app

import android.app.UiAutomation
import android.content.Intent
import android.graphics.Rect
import android.os.SystemClock
import android.view.InputDevice
import android.view.MotionEvent
import android.view.accessibility.AccessibilityNodeInfo
import androidx.core.view.allViews
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.app.databinding.LaunchCapsuleBinding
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
    fun crashedPageRetriesIntoTheInteractiveDashboard() = runBlocking {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        // A connected UiAutomation enables accessibility, so Gecko exposes the page's nodes.
        val automation = instrumentation.uiAutomation
        val intent = Intent(instrumentation.targetContext, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val activity = instrumentation.startActivitySync(intent) as MainActivity
        try {
            awaitUi { capsule(activity) == null }
            val first = withContext(Dispatchers.Main) {
                session(activity).also { it.loadUri("about:crashcontent") }
            }
            awaitUi { capsule(activity)?.capsuleRetry?.isShown == true }
            withContext(Dispatchers.Main) {
                val failure = checkNotNull(capsule(activity))
                check(failure.capsuleDetails.text.isNotEmpty())
                failure.capsuleRetry.performClick()
            }
            awaitUi { capsule(activity) == null }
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

    /** The launch screen's status capsule while it is on screen. */
    private fun capsule(activity: MainActivity): LaunchCapsuleBinding? =
        activity.window.decorView.allViews.filterIsInstance<DashboardStatusCapsule>()
            .singleOrNull()?.let(LaunchCapsuleBinding::bind)

    private fun session(activity: MainActivity): GeckoSession = checkNotNull(
        activity.window.decorView.allViews.filterIsInstance<GeckoView>().single().session,
    )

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

    private fun find(node: AccessibilityNodeInfo, label: String): AccessibilityNodeInfo? {
        if (node.text?.toString() == label || node.contentDescription?.toString() == label) {
            return node
        }
        for (i in 0 until node.childCount) {
            node.getChild(i)?.let { find(it, label) }?.let { return it }
        }
        return null
    }

    private suspend fun awaitUi(visible: () -> Boolean) = withTimeout(180.seconds) {
        while (!withContext(Dispatchers.Main) { visible() }) delay(50)
    }
}
